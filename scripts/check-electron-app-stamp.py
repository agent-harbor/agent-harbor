#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Read the version and revision stamp back from a packaged Electron app.

specs/Packaging.md § "Version and revision stamp", "Checked": each release job
reads the stamp from the app it packaged. The version (`version` of the
packaged `package.json`, what `app.getVersion()` returns) must equal the tag,
or in a dry run the version the job built at, and the revision
(`agentHarbor.revision`) must be the job's commit. A mismatch, or a revision
that is missing or `unknown`, exits 1.

`--app` takes any of the layouts the release builds:

* electron-builder's unpacked tree (`linux-unpacked/`, `win-unpacked/`,
  `win-arm64-unpacked/`), whose `resources/app.asar` holds the app;
* a macOS `.app`, with `Contents/Resources/app.asar` (electron-builder) or
  `Contents/Resources/app/` (the Nix-built app, nix/macos-app.nix);
* a `resources/` directory, an `app.asar` or an app directory itself.

The asar reader follows the archive format of `@electron/asar`
(https://github.com/electron/asar#format): a Chromium pickle of the header
size, then a pickle holding the JSON header, then the file data, at the
offset each header entry gives, from the end of the header.

Usage:
    check-electron-app-stamp.py --app PATH --ref REF --revision SHA [--dry-run-version V]

`--ref` is GITHUB_REF: on `refs/tags/v<version>` the expected version is
`<version>`; on any other ref it is `--dry-run-version`, which a dry run must
pass (exit 2 without it).
"""

from __future__ import annotations

import argparse
import json
import re
import struct
import sys
from pathlib import Path
from typing import Any

REVISION_PATTERN = re.compile(r"[0-9a-f]{12}")


class StampError(Exception):
    """The app cannot be read, or its stamp does not match."""


def _read_asar_file(archive: Path, name: str) -> bytes:
    """The bytes of top-level file `name` in the asar `archive`."""
    with archive.open("rb") as handle:
        prefix = handle.read(16)
        if len(prefix) != 16:
            raise StampError(f"{archive} is too short to be an asar archive")
        # Pickle 1: payload size 4, then the size of pickle 2. Pickle 2: its
        # payload size, then the JSON string's length, then the string.
        size_field, header_size, _payload, json_length = struct.unpack("<4I", prefix)
        if size_field != 4 or json_length > header_size:
            raise StampError(f"{archive} has no asar header")
        try:
            header = json.loads(handle.read(json_length).decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise StampError(f"{archive} has an unreadable asar header: {exc}") from exc
        entry = header.get("files", {}).get(name) if isinstance(header, dict) else None
        if not isinstance(entry, dict) or "offset" not in entry or "size" not in entry:
            raise StampError(f"{archive} holds no {name}")
        if entry.get("unpacked"):
            unpacked = archive.with_name(archive.name + ".unpacked") / name
            return unpacked.read_bytes()
        handle.seek(8 + header_size + int(entry["offset"]))
        data = handle.read(int(entry["size"]))
        if len(data) != int(entry["size"]):
            raise StampError(f"{archive} is truncated in {name}")
        return data


def read_package_json(app: Path) -> dict[str, Any]:
    """The packaged app's package.json, from any layout the module docstring lists."""
    candidates = [app, app / "resources", app / "Contents" / "Resources"]
    for base in candidates:
        if base.is_file() and base.suffix == ".asar":
            raw = _read_asar_file(base, "package.json")
        elif (base / "app.asar").is_file():
            raw = _read_asar_file(base / "app.asar", "package.json")
        elif (base / "app" / "package.json").is_file():
            raw = (base / "app" / "package.json").read_bytes()
        elif base == app and (base / "package.json").is_file():
            raw = (base / "package.json").read_bytes()
        else:
            continue
        try:
            metadata = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as exc:
            raise StampError(f"the package.json of {app} is not JSON: {exc}") from exc
        if not isinstance(metadata, dict):
            raise StampError(f"the package.json of {app} is not a JSON object")
        return metadata
    raise StampError(f"no packaged app at {app} (looked for app.asar, app/package.json and package.json)")


def expected_version(ref: str, dry_run_version: str | None) -> str:
    """The version a job on `ref` must have packaged."""
    if ref.startswith("refs/tags/v"):
        return ref.removeprefix("refs/tags/v")
    if not dry_run_version:
        raise ValueError(f"{ref} is not a release tag: pass --dry-run-version, the version the job built at")
    return dry_run_version


def check_stamp(metadata: dict[str, Any], version: str, revision: str) -> str:
    """`<version> (<revision>)` of a matching stamp; StampError naming each mismatch."""
    actual_version = metadata.get("version")
    section = metadata.get("agentHarbor")
    actual_revision = section.get("revision") if isinstance(section, dict) else None
    wanted_revision = revision.strip().lower()[:12]
    problems = []
    if actual_version != version:
        problems.append(f"version is {actual_version!r}, expected {version!r}")
    if not isinstance(actual_revision, str) or not REVISION_PATTERN.fullmatch(actual_revision):
        problems.append(f"revision is {actual_revision!r}, not a 12-character commit")
    elif actual_revision != wanted_revision:
        problems.append(f"revision is {actual_revision!r}, expected {wanted_revision!r} (the job's commit)")
    if problems:
        raise StampError("; ".join(problems))
    return f"{actual_version} ({actual_revision})"


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--app", type=Path, required=True, help="the packaged app (see the module docstring)")
    parser.add_argument("--ref", required=True, help="GITHUB_REF of the job")
    parser.add_argument("--revision", required=True, help="the job's commit (GITHUB_SHA)")
    parser.add_argument("--dry-run-version", help="the version a non-tag run built at")
    args = parser.parse_args(argv)
    if not re.fullmatch(r"[0-9a-fA-F]{12,40}", args.revision.strip()):
        print(f"check-electron-app-stamp: --revision is not a commit: {args.revision!r}", file=sys.stderr)
        return 2
    try:
        version = expected_version(args.ref, args.dry_run_version)
    except ValueError as exc:
        print(f"check-electron-app-stamp: {exc}", file=sys.stderr)
        return 2
    try:
        reported = check_stamp(read_package_json(args.app), version, args.revision)
    except (StampError, OSError) as exc:
        print(f"check-electron-app-stamp: {args.app}: {exc}", file=sys.stderr)
        return 1
    print(f"check-electron-app-stamp: {args.app} reports {reported}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
