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
  `extraResources` / `extraFiles` entries do.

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
import os
import plistlib
import shutil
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


class AssemblyError(Exception):
    """Raised when the inputs cannot produce a valid bundle."""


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
) -> Path:
    """Build the branded bundle at `output` and return its path.

    `resources` entries are copied below `Contents/Resources/` and
    `contents_files` entries below `Contents/` (electron-builder's
    `extraResources` and `extraFiles`). `output` must not exist yet.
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

    output.parent.mkdir(parents=True, exist_ok=True)
    shutil.copytree(electron_app, output, symlinks=True)
    _make_writable(output)

    rename_helpers(output, spec)
    configure_main_bundle(output, spec)

    contents = output / "Contents"
    _copy_into(app_dir, contents / "Resources" / "app")
    for src, rel_path in resource_targets:
        _copy_into(src, contents / "Resources" / rel_path)
    for src, rel_path in contents_targets:
        _copy_into(src, contents / rel_path)
    return output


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
        )
    except AssemblyError as exc:
        print(f"assemble-macos-app: error: {exc}", file=sys.stderr)
        return 1
    print(f"assemble-macos-app: wrote {app}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
