#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Assemble `Agent Harbor.app` from a stock Electron.app without electron-builder.

The Nix flake output `agent-harbor-macos-app` (nix/macos-app.nix) cannot run
electron-builder: it downloads Electron and its helper tools at build time and
drives Apple's `codesign`, neither of which exists in the Nix build sandbox.
This script performs the part of electron-builder's macOS packager that turns
the upstream `Electron.app` into a branded application, so that the bundle the
flake produces has the same layout as the one `electron-builder --mac --dir`
writes from `electron-app/electron-builder.yml`:

* the main executable `Contents/MacOS/Electron` is renamed to the product name,
  and the helper apps in `Contents/Frameworks/` (`Electron Helper.app`,
  `Electron Helper (GPU).app`, ...) are renamed to `<product> Helper*.app`
  together with their executables and Info.plist identity keys;
* the main Info.plist receives the bundle identifier, name, version, icon,
  category, URL scheme (`protocols:`) and `mac.extendInfo` keys;
* the application payload is placed at `Contents/Resources/app/` (Electron
  loads `Resources/app` when there is no `app.asar`), and every additional
  resource lands under `Contents/Resources/` or `Contents/` as the
  `extraResources` / `extraFiles` entries do;
* with `--same-build-cli`, the identity (exact path and code-directory hash)
  of the standalone `ah` built from the same revision is recorded in
  `Contents/Resources/cli/same-build-cli`, so the bundled daemon accepts that
  CLI as "signed like the daemon" (specs/Sensitive-Data-Sources.md § "Daemon
  authentication as implemented (SDS5)"; the reader is
  crates/ah-ipc/src/codesign/same_build_cli.rs).

Reference for the renaming rules and Info.plist keys:
https://github.com/electron-userland/electron-builder/blob/master/packages/app-builder-lib/src/electron/electronMac.ts
Electron's own description of manual rebranding:
https://www.electronjs.org/docs/latest/tutorial/application-distribution#rebranding-with-downloaded-binaries

Code signing is deliberately NOT done here: the Nix derivation signs the
finished bundle with `rcodesign` (ad hoc), and a release pipeline re-signs it
with a Developer ID identity. The script is pure Python (stdlib `plistlib`) so
it runs identically on macOS and Linux; the Linux flake check and the unit
tests in scripts/test_assemble_macos_app.py exercise it against a synthetic
Electron.app fixture.

Usage (see --help for every option):

    assemble-macos-app.py \\
        --electron-app Electron.app --output "Agent Harbor.app" \\
        --product-name "Agent Harbor" --bundle-id com.agentharbor.AgentHarbor \\
        --version 0.6.15 --icon icon.icns --app-dir <payload> \\
        --resource <src>=cli/ah --contents-file <src>=Resources/daemons/x.plist
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import plistlib
import re
import shutil
import stat
import struct
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

ELECTRON_EXECUTABLE = "Electron"
ELECTRON_HELPER_PREFIX = "Electron Helper"
# The helper variants Electron has shipped since v6; the suffix after
# "Electron Helper" selects the bundle identifier electron-builder assigns.
# electronMac.ts: `${helperBundleIdentifier}` plus `.renderer`, `.plugin`,
# `.gpu` for the three specialised helpers, and `.EH`/`.NP` for the legacy
# (pre-v6) helpers that a current Electron no longer contains.
HELPER_ID_SUFFIXES = {
    "": "",
    " (Renderer)": ".renderer",
    " (Plugin)": ".plugin",
    " (GPU)": ".gpu",
    " EH": ".EH",
    " NP": ".NP",
}


# The same-build CLI record, relative to `Contents/`. Its name and format are
# defined by crates/ah-ipc/src/codesign/same_build_cli.rs (RECORD_FILE_NAME),
# which reads it from the directory of the bundled `ah`.
SAME_BUILD_CLI_RECORD = Path("Resources") / "cli" / "same-build-cli"
SAME_BUILD_CLI_FORMAT = "1"

# Mach-O and code-signature constants, from xnu's EXTERNAL_HEADERS/mach-o/loader.h
# and osfmk/kern/cs_blobs.h:
# https://github.com/apple-oss-distributions/xnu/blob/main/EXTERNAL_HEADERS/mach-o/loader.h
# https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/kern/cs_blobs.h
MH_MAGIC_64 = 0xFEEDFACF
MH_EXECUTE = 0x2
FAT_MAGICS = {0xCAFEBABE, 0xBEBAFECA, 0xCAFEBABF, 0xBFBAFECA}
LC_CODE_SIGNATURE = 0x1D
CSMAGIC_EMBEDDED_SIGNATURE = 0xFADE0CC0
CSMAGIC_CODEDIRECTORY = 0xFADE0C02
CSSLOT_CODEDIRECTORY = 0
CSSLOT_ALTERNATE_CODEDIRECTORIES = 0x1000
CSSLOT_ALTERNATE_CODEDIRECTORY_MAX = 5
CS_CDHASH_LEN = 20
# CS_HASHTYPE_* -> hash function. SHA256_TRUNCATED hashes with SHA-256 and
# keeps 20 bytes, which is what every cdhash keeps anyway.
CS_HASH_FUNCTIONS = {1: "sha1", 2: "sha256", 3: "sha256", 4: "sha384"}
# The order in which macOS picks the code directory that identifies the code
# (xnu `hashPriorities` in bsd/kern/ubc_subr.c; Security's CodeDirectory.cpp
# uses the same list): strongest first.
CS_HASH_PRIORITY = (4, 2, 3, 1)


class AssemblyError(Exception):
    """Raised when the inputs cannot produce a valid bundle."""


def macho_cdhash(path: Path) -> bytes:
    """The cdhash of the thin 64-bit Mach-O executable at `path`.

    This is the value macOS reports as the code's identity
    (`kSecCodeInfoUnique`, `codesign -dvvv` "CDHash="): the hash of the
    embedded signature's code directory with the strongest hash type, computed
    with that hash type and truncated to 20 bytes. Universal binaries are
    refused, because the slice that runs (and so the cdhash) depends on the
    machine.
    """
    try:
        data = path.read_bytes()
    except OSError as exc:
        raise AssemblyError(f"cannot read {path}: {exc}") from exc

    def u32(fmt: str, offset: int) -> int:
        if offset < 0 or offset + 4 > len(data):
            raise AssemblyError(f"{path}: truncated Mach-O (offset {offset})")
        return struct.unpack_from(fmt, data, offset)[0]

    magic_be = u32(">I", 0)
    if magic_be in FAT_MAGICS:
        raise AssemblyError(f"{path}: universal binaries are not supported; record a thin slice")
    if u32("<I", 0) != MH_MAGIC_64:
        raise AssemblyError(f"{path}: not a little-endian 64-bit Mach-O file")
    if u32("<I", 12) != MH_EXECUTE:
        raise AssemblyError(f"{path}: not a Mach-O executable")
    ncmds, sizeofcmds = u32("<I", 16), u32("<I", 20)
    offset, end = 32, 32 + sizeofcmds
    if end > len(data):
        raise AssemblyError(f"{path}: load commands run past the end of the file")
    signature = None
    for _ in range(ncmds):
        cmd, cmdsize = u32("<I", offset), u32("<I", offset + 4)
        if cmdsize < 8 or offset + cmdsize > end:
            raise AssemblyError(f"{path}: malformed load command at offset {offset}")
        if cmd == LC_CODE_SIGNATURE:
            signature = (u32("<I", offset + 8), u32("<I", offset + 12))
        offset += cmdsize
    if signature is None:
        raise AssemblyError(f"{path}: not code-signed (no LC_CODE_SIGNATURE)")
    sig_off, sig_size = signature
    if sig_off + sig_size > len(data) or sig_size < 12:
        raise AssemblyError(f"{path}: the code signature lies outside the file")

    # The superblob and its blobs are big-endian.
    if u32(">I", sig_off) != CSMAGIC_EMBEDDED_SIGNATURE:
        raise AssemblyError(f"{path}: the code signature is not an embedded signature")
    sb_length, count = u32(">I", sig_off + 4), u32(">I", sig_off + 8)
    if sb_length > sig_size or 12 + 8 * count > sb_length:
        raise AssemblyError(f"{path}: malformed code signature superblob")
    directories: list[tuple[int, bytes]] = []
    for index in range(count):
        slot = u32(">I", sig_off + 12 + 8 * index)
        blob_off = u32(">I", sig_off + 16 + 8 * index)
        is_cd_slot = slot == CSSLOT_CODEDIRECTORY or (
            CSSLOT_ALTERNATE_CODEDIRECTORIES
            <= slot
            < CSSLOT_ALTERNATE_CODEDIRECTORIES + CSSLOT_ALTERNATE_CODEDIRECTORY_MAX
        )
        if not is_cd_slot:
            continue
        start = sig_off + blob_off
        if blob_off + 8 > sb_length or u32(">I", start) != CSMAGIC_CODEDIRECTORY:
            raise AssemblyError(f"{path}: slot {slot:#x} does not hold a code directory")
        length = u32(">I", start + 4)
        if length < 38 or blob_off + length > sb_length:
            raise AssemblyError(f"{path}: the code directory in slot {slot:#x} is truncated")
        blob = data[start : start + length]
        directories.append((blob[37], blob))
    if not directories:
        raise AssemblyError(f"{path}: the code signature has no code directory")
    for hash_type in CS_HASH_PRIORITY:
        for found_type, blob in directories:
            if found_type == hash_type:
                digest = hashlib.new(CS_HASH_FUNCTIONS[hash_type], blob).digest()
                return digest[:CS_CDHASH_LEN]
    types = sorted({found for found, _ in directories})
    raise AssemblyError(f"{path}: no code directory with a known hash type (found {types})")


def same_build_cli_record(executable: Path) -> str:
    """The record naming `executable` (format: same_build_cli.rs).

    The path must be absolute and canonical (no symlink, `.`/`..` or doubled
    `/`), because the daemon compares it with the peer's resolved executable
    path as a whole; a Nix store path such as
    `/nix/store/<hash>-agent-harbor-cli-<version>/bin/.ah-wrapped` is.
    """
    text = str(executable)
    if not executable.is_absolute() or os.path.realpath(text) != text:
        raise AssemblyError(f"the same-build CLI must be an absolute, canonical path: {text}")
    if any(char in text for char in "\n\r"):
        raise AssemblyError(f"the same-build CLI path contains a line break: {text!r}")
    if not executable.is_file():
        raise AssemblyError(f"the same-build CLI is not a file: {text}")
    return same_build_cli_record_text(text, macho_cdhash(executable).hex())


def same_build_cli_record_text(executable: str, cdhash_hex: str) -> str:
    """The record text for `executable` with code-directory hash `cdhash_hex`.

    Shared with scripts/fleet_sign_macos.py, which writes the record of the
    CI-signed fleet bundle: there the executable is the path a fleet Mac
    installs the signed standalone `ah` at, which does not exist on the
    signing runner, so the caller supplies the cdhash of the signed file.
    """
    if not executable.startswith("/") or any(char in executable for char in "\n\r"):
        raise AssemblyError(f"the same-build CLI must be an absolute path on one line: {executable!r}")
    if len(cdhash_hex) != 2 * CS_CDHASH_LEN or any(c not in "0123456789abcdef" for c in cdhash_hex):
        raise AssemblyError(f"not a lowercase hex cdhash of {CS_CDHASH_LEN} bytes: {cdhash_hex!r}")
    return (
        "# The CLI built from the same revision as this app, which the bundled\n"
        "# daemon accepts as signed like itself. Written by\n"
        "# scripts/assemble-macos-app.py; read by\n"
        "# crates/ah-ipc/src/codesign/same_build_cli.rs.\n"
        f"format={SAME_BUILD_CLI_FORMAT}\n"
        f"executable={executable}\n"
        f"cdhash={cdhash_hex}\n"
    )


@dataclass
class AppSpec:
    """Everything that identifies the branded application.

    Mirrors the electron-builder configuration keys the macOS packager reads:
    `appId`, `productName`, `copyright`, `mac.category`, `mac.icon`,
    `mac.extendInfo` and `protocols`.
    """

    product_name: str
    bundle_id: str
    version: str
    build_version: str | None = None
    icon: Path | None = None
    category: str | None = None
    copyright: str | None = None
    url_schemes: list[tuple[str, list[str]]] = field(default_factory=list)
    extend_info: dict[str, Any] = field(default_factory=dict)

    @property
    def helper_bundle_id(self) -> str:
        # electron-builder's default `mac.helperBundleId` is `${appId}.helper`.
        return f"{self.bundle_id}.helper"


def _read_plist(path: Path) -> dict[str, Any]:
    try:
        with path.open("rb") as handle:
            data = plistlib.load(handle)
    except FileNotFoundError as exc:
        raise AssemblyError(f"missing Info.plist: {path}") from exc
    except plistlib.InvalidFileException as exc:
        raise AssemblyError(f"unreadable Info.plist {path}: {exc}") from exc
    if not isinstance(data, dict):
        raise AssemblyError(f"Info.plist is not a dictionary: {path}")
    return data


def _write_plist(path: Path, data: dict[str, Any]) -> None:
    # Apple's tools accept both formats; XML keeps the result diffable and is
    # what electron-builder writes.
    with path.open("wb") as handle:
        plistlib.dump(data, handle, fmt=plistlib.FMT_XML, sort_keys=True)


def _make_writable(root: Path) -> None:
    """Grant the owner write access to a copied tree.

    The Electron.app source is a read-only Nix store path, and `copytree`
    preserves modes, so nothing in the copy could be renamed or edited until
    the owner bits are widened. Symlinks are skipped: chmod would follow them
    out of the tree (Electron's frameworks use relative `Versions/Current`
    links, which `copytree(symlinks=True)` keeps as links).
    """
    for dirpath, dirnames, filenames in os.walk(root):
        for name in dirnames + filenames:
            path = Path(dirpath) / name
            if path.is_symlink():
                continue
            path.chmod(path.stat().st_mode | 0o200)
    root.chmod(root.stat().st_mode | 0o200)


def _copy_into(src: Path, dest: Path) -> None:
    """Copy a file or directory tree to `dest`, creating parents.

    Mirrors an electron-builder `extraResources`/`extraFiles` entry with the
    `**/*` filter: the whole source is copied. A missing source is an error
    here, unlike electron-builder, which silently drops it (the failure mode
    documented in scripts/stage-darwin-cli-binaries.sh).
    """
    if not src.exists():
        raise AssemblyError(f"resource source does not exist: {src}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    if dest.exists() or dest.is_symlink():
        raise AssemblyError(f"resource destination already populated: {dest}")
    if src.is_dir():
        shutil.copytree(src, dest, symlinks=True)
        _make_writable(dest)
    else:
        shutil.copy2(src, dest)
        dest.chmod(dest.stat().st_mode | 0o200)


def _safe_relative(rel: str) -> Path:
    """Validate a bundle-relative destination (no absolute paths, no `..`)."""
    path = Path(rel)
    if not rel or path.is_absolute() or not path.parts or ".." in path.parts:
        raise AssemblyError(f"destination must be a relative path inside the bundle: {rel!r}")
    return path


def rename_helpers(app: Path, spec: AppSpec) -> list[Path]:
    """Rebrand every `Electron Helper*.app` in Contents/Frameworks.

    Returns the new helper bundle paths. Each helper keeps Electron's
    Info.plist, with its executable, names and identifier rewritten the way
    electron-builder's `configureHelper` does.
    """
    frameworks = app / "Contents" / "Frameworks"
    renamed: list[Path] = []
    if not frameworks.is_dir():
        raise AssemblyError(f"Electron.app has no Contents/Frameworks: {frameworks}")
    for helper in sorted(frameworks.iterdir()):
        if not (helper.suffix == ".app" and helper.name.startswith(ELECTRON_HELPER_PREFIX)):
            continue
        suffix = helper.name[len(ELECTRON_HELPER_PREFIX) : -len(".app")]
        if suffix not in HELPER_ID_SUFFIXES:
            raise AssemblyError(f"unrecognised Electron helper bundle: {helper.name}")
        old_exec_name = f"{ELECTRON_HELPER_PREFIX}{suffix}"
        new_exec_name = f"{spec.product_name} Helper{suffix}"
        macos_dir = helper / "Contents" / "MacOS"
        old_exec = macos_dir / old_exec_name
        if not old_exec.is_file():
            raise AssemblyError(f"helper executable missing: {old_exec}")
        old_exec.rename(macos_dir / new_exec_name)

        plist_path = helper / "Contents" / "Info.plist"
        plist = _read_plist(plist_path)
        plist["CFBundleExecutable"] = new_exec_name
        plist["CFBundleName"] = new_exec_name
        plist["CFBundleDisplayName"] = new_exec_name
        plist["CFBundleIdentifier"] = spec.helper_bundle_id + HELPER_ID_SUFFIXES[suffix]
        plist["CFBundleShortVersionString"] = spec.version
        plist["CFBundleVersion"] = spec.build_version or spec.version
        _write_plist(plist_path, plist)

        new_helper = frameworks / f"{new_exec_name}.app"
        helper.rename(new_helper)
        renamed.append(new_helper)
    if not renamed:
        raise AssemblyError(f"no Electron helper apps found in {frameworks}")
    return renamed


def configure_main_bundle(app: Path, spec: AppSpec) -> None:
    """Rename the main executable and rewrite the main Info.plist."""
    contents = app / "Contents"
    old_exec = contents / "MacOS" / ELECTRON_EXECUTABLE
    if not old_exec.is_file():
        raise AssemblyError(f"Electron main executable missing: {old_exec}")
    old_exec.rename(contents / "MacOS" / spec.product_name)

    resources = contents / "Resources"
    # Electron's bundled default app is the "drag your app here" placeholder;
    # electron-builder removes it so it can never be loaded instead of ours.
    default_app = resources / "default_app.asar"
    if default_app.exists():
        default_app.unlink()

    plist_path = contents / "Info.plist"
    plist = _read_plist(plist_path)
    plist["CFBundleExecutable"] = spec.product_name
    plist["CFBundleName"] = spec.product_name
    plist["CFBundleDisplayName"] = spec.product_name
    plist["CFBundleIdentifier"] = spec.bundle_id
    plist["CFBundleShortVersionString"] = spec.version
    plist["CFBundleVersion"] = spec.build_version or spec.version
    if spec.icon is not None:
        old_icon_name = plist.get("CFBundleIconFile")
        if isinstance(old_icon_name, str) and old_icon_name:
            old_icon = resources / (
                old_icon_name if old_icon_name.endswith(".icns") else f"{old_icon_name}.icns"
            )
            if old_icon.exists():
                old_icon.unlink()
        shutil.copy2(spec.icon, resources / "icon.icns")
        (resources / "icon.icns").chmod(0o644)
        plist["CFBundleIconFile"] = "icon.icns"
    if spec.category:
        plist["LSApplicationCategoryType"] = spec.category
    if spec.copyright:
        plist["NSHumanReadableCopyright"] = spec.copyright
    if spec.url_schemes:
        plist["CFBundleURLTypes"] = [
            {"CFBundleURLName": name, "CFBundleURLSchemes": list(schemes)}
            for name, schemes in spec.url_schemes
        ]
    # electron-builder's asar integrity key describes an app.asar this bundle
    # does not have; a stale value would make Electron reject the payload when
    # the integrity fuse is enabled.
    plist.pop("ElectronAsarIntegrity", None)
    plist.update(spec.extend_info)
    _write_plist(plist_path, plist)


def assemble(
    electron_app: Path,
    output: Path,
    spec: AppSpec,
    app_dir: Path,
    resources: list[tuple[Path, str]],
    contents_files: list[tuple[Path, str]],
    same_build_cli: Path | None = None,
    source_revision: str | None = None,
) -> Path:
    """Build the branded bundle at `output` and return its path.

    `resources` entries are copied below `Contents/Resources/` and
    `contents_files` entries below `Contents/` (electron-builder's
    `extraResources` and `extraFiles`). `same_build_cli`, when given, is the
    real executable of the standalone `ah` from the same build, recorded in
    `Contents/Resources/cli/same-build-cli`. `source_revision`, when given,
    is the commit the bundle was built from (12 to 40 hexadecimal characters):
    its 12-character form is written into `Contents/Resources/app/package.json`
    as `agentHarbor.revision`, which the main process reports
    (specs/Packaging.md § "Version and revision stamp"). `output` must not
    exist yet.
    """
    if not (electron_app / "Contents" / "Info.plist").is_file():
        raise AssemblyError(f"not an Electron.app bundle: {electron_app}")
    if output.exists() or output.is_symlink():
        raise AssemblyError(f"output already exists: {output}")
    if not app_dir.is_dir() or not (app_dir / "package.json").is_file():
        raise AssemblyError(f"application payload must be a directory with package.json: {app_dir}")
    if spec.icon is not None and not spec.icon.is_file():
        raise AssemblyError(f"icon not found: {spec.icon}")
    if not spec.product_name or "/" in spec.product_name:
        raise AssemblyError(f"invalid product name: {spec.product_name!r}")
    # Validate every destination before writing anything.
    resource_targets = [(src, _safe_relative(rel)) for src, rel in resources]
    contents_targets = [(src, _safe_relative(rel)) for src, rel in contents_files]
    record = None if same_build_cli is None else same_build_cli_record(same_build_cli)
    revision = None if source_revision is None else _short_revision(source_revision)

    output.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(electron_app, output, symlinks=True)
    _make_writable(output)

    rename_helpers(output, spec)
    configure_main_bundle(output, spec)

    contents = output / "Contents"
    _copy_into(app_dir, contents / "Resources" / "app")
    if revision is not None:
        _stamp_revision(contents / "Resources" / "app" / "package.json", revision)
    for src, rel_path in resource_targets:
        _copy_into(src, contents / "Resources" / rel_path)
    for src, rel_path in contents_targets:
        _copy_into(src, contents / rel_path)
    if record is not None:
        record_path = contents / SAME_BUILD_CLI_RECORD
        if not record_path.parent.is_dir():
            raise AssemblyError(
                f"--same-build-cli needs the bundled CLI at {record_path.parent.relative_to(output)}"
            )
        if record_path.exists() or record_path.is_symlink():
            raise AssemblyError(f"resource destination already populated: {record_path}")
        record_path.write_text(record)
        # Read-only, and writable by neither group nor others: the daemon
        # refuses a record anyone but its owner could have changed.
        record_path.chmod(0o444)
    return output


def _short_revision(value: str) -> str:
    """The 12-character form of a 12- to 40-character commit, or AssemblyError."""
    normalized = value.strip().lower()
    if not re.fullmatch(r"[0-9a-f]{12,40}", normalized):
        raise AssemblyError(f"source revision is not a commit: {value!r}")
    return normalized[:12]


def _stamp_revision(package_json: Path, revision: str) -> None:
    """Set `agentHarbor.revision` in the bundle's copy of the app's package.json.

    The copy comes from a read-only store path, so it is made writable first;
    the payload itself is never written.
    """
    try:
        metadata = json.loads(package_json.read_text())
    except (OSError, ValueError) as exc:
        raise AssemblyError(f"cannot read {package_json}: {exc}") from exc
    if not isinstance(metadata, dict):
        raise AssemblyError(f"{package_json} is not a JSON object")
    section = metadata.get("agentHarbor")
    metadata["agentHarbor"] = {**(section if isinstance(section, dict) else {}), "revision": revision}
    package_json.chmod(package_json.stat().st_mode | stat.S_IWUSR)
    package_json.write_text(json.dumps(metadata, indent=2) + "\n")


def _parse_mapping(value: str) -> tuple[Path, str]:
    src, sep, dest = value.partition("=")
    if not sep or not src or not dest:
        raise argparse.ArgumentTypeError(f"expected SRC=DEST, got {value!r}")
    return Path(src), dest


def _parse_url_scheme(value: str) -> tuple[str, list[str]]:
    name, sep, schemes = value.partition("=")
    scheme_list = [s for s in schemes.split(",") if s]
    if not sep or not name or not scheme_list:
        raise argparse.ArgumentTypeError(f"expected NAME=SCHEME[,SCHEME...], got {value!r}")
    return name, scheme_list


def _parse_info(value: str) -> tuple[str, str]:
    key, sep, text = value.partition("=")
    if not sep or not key:
        raise argparse.ArgumentTypeError(f"expected KEY=VALUE, got {value!r}")
    return key, text


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--electron-app", type=Path, required=True, help="upstream Electron.app")
    parser.add_argument("--output", type=Path, required=True, help="bundle path to create")
    parser.add_argument("--product-name", required=True)
    parser.add_argument("--bundle-id", required=True)
    parser.add_argument("--version", required=True, help="CFBundleShortVersionString")
    parser.add_argument("--build-version", help="CFBundleVersion (defaults to --version)")
    parser.add_argument("--icon", type=Path, help=".icns file for the main bundle")
    parser.add_argument("--category", help="LSApplicationCategoryType")
    parser.add_argument("--copyright", help="NSHumanReadableCopyright")
    parser.add_argument(
        "--url-scheme",
        type=_parse_url_scheme,
        action="append",
        default=[],
        metavar="NAME=SCHEME[,SCHEME]",
        help="CFBundleURLTypes entry (electron-builder `protocols:`)",
    )
    parser.add_argument(
        "--info",
        type=_parse_info,
        action="append",
        default=[],
        metavar="KEY=VALUE",
        help="extra string key for the main Info.plist (mac.extendInfo)",
    )
    parser.add_argument("--app-dir", type=Path, required=True, help="payload for Resources/app")
    parser.add_argument(
        "--resource",
        type=_parse_mapping,
        action="append",
        default=[],
        metavar="SRC=DEST",
        help="copy SRC to Contents/Resources/DEST (extraResources)",
    )
    parser.add_argument(
        "--contents-file",
        type=_parse_mapping,
        action="append",
        default=[],
        metavar="SRC=DEST",
        help="copy SRC to Contents/DEST (extraFiles)",
    )
    parser.add_argument(
        "--same-build-cli",
        type=Path,
        metavar="EXECUTABLE",
        help="record this standalone `ah` executable (same build) as trusted by the bundled daemon",
    )
    parser.add_argument(
        "--source-revision",
        metavar="COMMIT",
        help="stamp this commit into Resources/app/package.json as agentHarbor.revision",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    spec = AppSpec(
        product_name=args.product_name,
        bundle_id=args.bundle_id,
        version=args.version,
        build_version=args.build_version,
        icon=args.icon,
        category=args.category,
        copyright=args.copyright,
        url_schemes=args.url_scheme,
        extend_info=dict(args.info),
    )
    try:
        app = assemble(
            electron_app=args.electron_app,
            output=args.output,
            spec=spec,
            app_dir=args.app_dir,
            resources=args.resource,
            contents_files=args.contents_file,
            same_build_cli=args.same_build_cli,
            source_revision=args.source_revision,
        )
    except AssemblyError as exc:
        print(f"assemble-macos-app: error: {exc}", file=sys.stderr)
        return 1
    print(f"assemble-macos-app: wrote {app}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
