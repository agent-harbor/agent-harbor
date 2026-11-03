#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Fail a macOS release when `Agent Harbor.app` lacks a working Background Process.

The GUI starts the Tier-1 Background Process (`ah-background`: tray icon,
global shortcuts, launcher, hold-to-talk) from its own bundle inside the app,
`Contents/Library/LoginItems/Agent Harbor Background Process.app`
(specs/Auto-Daemonization.md, "Tier 1"; specs/Packaging.md, "macOS App Bundle
Structure"). Every step that puts it there degrades silently when an input is
missing: electron-builder drops an `extraResources` entry whose source does not
exist, afterPack.cjs skips the bundle when `ah-background` was not staged, and a
re-sign that does not carry the bundle's own entitlements leaves it without
microphone access under the hardened runtime. Each of those still produces an
app that launches, so nothing downstream notices. This script is the check the
release workflow runs after the final re-sign (and again on the DMG) so that
such a build fails instead of shipping.

For every target it checks, in this order:

1. the nested bundle exists;
2. its Info.plist parses, its CFBundleIdentifier is
   com.agentharbor.AgentHarbor.BackgroundProcess and its CFBundleExecutable is
   `ah-background`;
3. `Contents/MacOS/ah-background` is a regular, executable file;
4. `ah-background` links only system libraries (`/usr/lib/`, `/System/`) and
   has no LC_RPATH into /nix/store: the bundle ships no dylibs, so anything
   else fails to load on a user's Mac (specs/Packaging.md, "Binary Portability
   Requirements"). Cargo's feature unification once made it link ONNX Runtime
   this way when it was built together with ah-cli;
5. the nested bundle's signed entitlements grant
   `com.apple.security.device.audio-input`;
6. `codesign --verify --deep --strict` passes on the nested bundle and on the
   whole app.

The checks that need Apple's tools (4 to 6) run only when the layout checks
(1 to 3) pass: the linkage or signature of a bundle with the wrong layout says
nothing useful, and skipping them keeps the report to the actual cause.

Targets are `.app` directories or `.dmg` images. A DMG is attached read-only at
a private mount point, the app at its root is checked, and the image is
detached again whatever the result.

Usage:
    check-macos-background-process.py <Agent Harbor.app | image.dmg>...

Exit status: 0 when every target passes, 1 when any check fails, 2 on a usage
error. Under GitHub Actions each failure is also emitted as an `::error::`
annotation (https://docs.github.com/en/actions/reference/workflow-commands-for-github-actions#setting-an-error-message).
"""

from __future__ import annotations

import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

# The facts below are fixed by crates/ah-background/macos/ (make-app-bundle.sh,
# Info.plist.in, entitlements.plist) and by specs/Auto-Daemonization.md.
BUNDLE_RELATIVE_PATH = Path("Contents/Library/LoginItems/Agent Harbor Background Process.app")
BUNDLE_ID = "com.agentharbor.AgentHarbor.BackgroundProcess"
EXECUTABLE_NAME = "ah-background"
REQUIRED_ENTITLEMENTS = ("com.apple.security.device.audio-input",)
# Install-name prefixes of the libraries every Mac has.
SYSTEM_LIBRARY_PREFIXES = ("/usr/lib/", "/System/Library/")
DEFAULT_APP_NAME = "Agent Harbor.app"
USAGE = "usage: check-macos-background-process.py <Agent Harbor.app | image.dmg>..."


@dataclass
class CheckResult:
    """The outcome of checking one target: what was checked and what failed."""

    target: Path
    failures: list[str] = field(default_factory=list)
    passed: list[str] = field(default_factory=list)

    @property
    def ok(self) -> bool:
        return not self.failures


def _apple_tool(name: str) -> str:
    """Return Apple's tool `name` (codesign, hdiutil, otool).

    The release workflow runs this script inside `nix develop`, whose PATH may
    put other builds first (cctools' otool) or leave /usr/bin out, so the
    system copy is preferred.
    """
    system = Path("/usr/bin") / name
    if system.exists():
        return str(system)
    found = shutil.which(name)
    if found is None:
        raise FileNotFoundError(f"{name} not found (it is part of macOS and its command line tools)")
    return found


def _codesign() -> str:
    return _apple_tool("codesign")


def _hdiutil() -> str:
    return _apple_tool("hdiutil")


def _run(args: list[str]) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(args, capture_output=True, check=False)


def _tail(data: bytes) -> str:
    """A tool's diagnostic output on one line, for an error message.

    codesign spreads one failure over several lines (for example the reason,
    then "In architecture: arm64e"), so all of them are kept.
    """
    lines = [line.strip() for line in data.decode(errors="replace").splitlines() if line.strip()]
    return "; ".join(lines) if lines else "(no output)"


def signed_entitlements(bundle: Path) -> dict:
    """Return the entitlements in `bundle`'s code signature.

    `codesign -d --entitlements - --xml` prints them as an XML property list
    (https://developer.apple.com/documentation/bundleresources/entitlements);
    a signature without entitlements prints nothing. Raises RuntimeError when
    codesign cannot read a signature at all (for example, an unsigned bundle).
    """
    result = _run([_codesign(), "-d", "--entitlements", "-", "--xml", str(bundle)])
    if result.returncode != 0:
        raise RuntimeError(_tail(result.stderr))
    text = result.stdout
    start = text.find(b"<?xml")
    if start < 0:
        start = text.find(b"<plist")
    if start < 0:
        return {}
    try:
        value = plistlib.loads(text[start:])
    except plistlib.InvalidFileException as error:  # malformed codesign output
        raise RuntimeError(f"unreadable entitlements: {error}") from error
    return value if isinstance(value, dict) else {}


def load_dependencies(binary: Path) -> list[str]:
    """Return the install names `binary` links (every architecture of a fat file).

    Parses `otool -L`, whose output is one header line per architecture
    ("<path> (architecture arm64):", or "<path>:" for a thin file) followed
    by one tab-indented "<install name> (compatibility version ...)" line per
    LC_LOAD_DYLIB-style command (https://keith.github.io/xcode-man-pages/otool.1.html).
    """
    result = _run([_apple_tool("otool"), "-L", str(binary)])
    if result.returncode != 0:
        raise RuntimeError(_tail(result.stderr))
    names = []
    for line in result.stdout.decode(errors="replace").splitlines():
        if not line.startswith("\t"):
            continue
        name = line.strip().split(" (compatibility version", 1)[0].split(" (current version", 1)[0]
        if name and name not in names:
            names.append(name)
    return names


def rpaths(binary: Path) -> list[str]:
    """Return the LC_RPATH entries of `binary`, from `otool -l`."""
    result = _run([_apple_tool("otool"), "-l", str(binary)])
    if result.returncode != 0:
        raise RuntimeError(_tail(result.stderr))
    found = []
    lines = result.stdout.decode(errors="replace").splitlines()
    for index, line in enumerate(lines):
        if line.strip() != "cmd LC_RPATH":
            continue
        for following in lines[index + 1:index + 4]:
            following = following.strip()
            if following.startswith("path "):
                path = following[len("path "):].rsplit(" (offset", 1)[0]
                if path not in found:
                    found.append(path)
                break
    return found


def _check_layout(app: Path, result: CheckResult) -> Path | None:
    """Checks 1 to 3. Returns the nested bundle path when they all pass."""
    bundle = app / BUNDLE_RELATIVE_PATH
    if not bundle.is_dir():
        result.failures.append(
            f"Background Process bundle missing: {BUNDLE_RELATIVE_PATH} not found in {app}"
        )
        return None
    result.passed.append(f"bundle present at {BUNDLE_RELATIVE_PATH}")

    layout_ok = True
    info_path = bundle / "Contents/Info.plist"
    try:
        with info_path.open("rb") as handle:
            info = plistlib.load(handle)
    except FileNotFoundError:
        info = None
        result.failures.append(f"Background Process Info.plist missing: {info_path}")
    except (plistlib.InvalidFileException, ValueError) as error:
        info = None
        result.failures.append(f"Background Process Info.plist unreadable ({error}): {info_path}")
    if info is None:
        layout_ok = False
    elif not isinstance(info, dict):
        layout_ok = False
        result.failures.append(f"Background Process Info.plist is not a dictionary: {info_path}")
    else:
        bundle_id = info.get("CFBundleIdentifier")
        if bundle_id != BUNDLE_ID:
            layout_ok = False
            result.failures.append(
                f"Background Process bundle id is {bundle_id!r}, expected {BUNDLE_ID!r} ({info_path})"
            )
        else:
            result.passed.append(f"CFBundleIdentifier {BUNDLE_ID}")
        executable_key = info.get("CFBundleExecutable")
        if executable_key != EXECUTABLE_NAME:
            layout_ok = False
            result.failures.append(
                f"Background Process CFBundleExecutable is {executable_key!r}, "
                f"expected {EXECUTABLE_NAME!r} ({info_path})"
            )

    executable = bundle / "Contents/MacOS" / EXECUTABLE_NAME
    if not executable.is_file():
        layout_ok = False
        result.failures.append(f"Background Process executable missing: {executable}")
    elif not os.access(executable, os.X_OK):
        layout_ok = False
        result.failures.append(f"Background Process executable is not executable: {executable}")
    else:
        result.passed.append(f"Contents/MacOS/{EXECUTABLE_NAME} present and executable")

    return bundle if layout_ok else None


def _check_linkage(bundle: Path, result: CheckResult) -> None:
    """Check 4."""
    executable = bundle / "Contents/MacOS" / EXECUTABLE_NAME
    try:
        dependencies = load_dependencies(executable)
        search_paths = rpaths(executable)
    except RuntimeError as error:
        result.failures.append(f"cannot read the load commands of {executable} ({error})")
        return
    foreign = [name for name in dependencies if not name.startswith(SYSTEM_LIBRARY_PREFIXES)]
    store_rpaths = [path for path in search_paths if "/nix/store/" in path]
    if foreign:
        result.failures.append(
            f"{EXECUTABLE_NAME} links non-system libraries {foreign}, which the "
            f"Background Process bundle does not ship (was it built together with "
            f"ah-cli, so that cargo unified ONNX Runtime into it?): {executable}"
        )
    if store_rpaths:
        result.failures.append(f"{EXECUTABLE_NAME} has LC_RPATH entries into /nix/store {store_rpaths}: {executable}")
    if not foreign and not store_rpaths:
        result.passed.append(f"{EXECUTABLE_NAME} links only system libraries")


def _check_signatures(app: Path, bundle: Path, result: CheckResult) -> None:
    """Checks 5 and 6."""
    try:
        entitlements = signed_entitlements(bundle)
    except RuntimeError as error:
        result.failures.append(
            f"cannot read the Background Process signature ({error}): {bundle}"
        )
    else:
        for key in REQUIRED_ENTITLEMENTS:
            if entitlements.get(key) is not True:
                result.failures.append(
                    f"Background Process signature lacks entitlement {key} "
                    f"(signed entitlements: {sorted(entitlements) or 'none'}): {bundle}"
                )
            else:
                result.passed.append(f"entitlement {key}")

    for target in (bundle, app):
        verify = _run([_codesign(), "--verify", "--deep", "--strict", str(target)])
        if verify.returncode != 0:
            result.failures.append(
                f"codesign --verify --deep --strict failed ({_tail(verify.stderr)}): {target}"
            )
        else:
            result.passed.append(f"codesign --verify --deep --strict {target.name}")


def check_app(app: Path) -> CheckResult:
    """Check one `Agent Harbor.app`; never raises for a defect in the app."""
    result = CheckResult(app)
    if not app.is_dir():
        result.failures.append(f"app bundle not found: {app}")
        return result
    bundle = _check_layout(app, result)
    if bundle is not None:
        _check_linkage(bundle, result)
        _check_signatures(app, bundle, result)
    return result


def _app_in_volume(volume: Path) -> Path | None:
    preferred = volume / DEFAULT_APP_NAME
    if preferred.is_dir():
        return preferred
    apps = [p for p in sorted(volume.glob("*.app")) if p.is_dir() and not p.is_symlink()]
    return apps[0] if len(apps) == 1 else None


def check_dmg(dmg: Path) -> CheckResult:
    """Attach `dmg` read-only, check the app at its root, and detach it."""
    if not dmg.is_file():
        result = CheckResult(dmg)
        result.failures.append(f"disk image not found: {dmg}")
        return result
    mount = Path(tempfile.mkdtemp(prefix="ah-bg-check-dmg-"))
    attach = _run([
        _hdiutil(), "attach", str(dmg), "-readonly", "-nobrowse", "-noautoopen",
        "-noverify", "-mountpoint", str(mount),
    ])
    if attach.returncode != 0:
        mount.rmdir()
        result = CheckResult(dmg)
        result.failures.append(f"hdiutil attach failed ({_tail(attach.stderr)}): {dmg}")
        return result
    try:
        app = _app_in_volume(mount)
        if app is None:
            result = CheckResult(dmg)
            entries = sorted(p.name for p in mount.iterdir())
            result.failures.append(
                f"no {DEFAULT_APP_NAME} at the root of {dmg} (found: {entries})"
            )
            return result
        inner = check_app(app)
        # Report against the image, naming the app inside it.
        result = CheckResult(dmg, inner.failures, inner.passed)
        result.passed.insert(0, f"{app.name} found in the image")
        return result
    finally:
        detach = _run([_hdiutil(), "detach", str(mount), "-quiet"])
        if detach.returncode != 0:
            _run([_hdiutil(), "detach", str(mount), "-force", "-quiet"])
        try:
            mount.rmdir()
        except OSError:
            pass


def check_target(target: Path) -> CheckResult:
    if target.suffix == ".dmg":
        return check_dmg(target)
    return check_app(target)


def _report(result: CheckResult) -> None:
    in_actions = os.environ.get("GITHUB_ACTIONS") == "true"
    if result.ok:
        print(f"OK: {result.target}")
        for item in result.passed:
            print(f"  - {item}")
        return
    print(f"FAILED: {result.target}", file=sys.stderr)
    for failure in result.failures:
        print(f"  error: {failure}", file=sys.stderr)
        if in_actions:
            print(f"::error::{failure}", file=sys.stderr)


def main(argv: list[str]) -> int:
    if any(arg in ("-h", "--help") for arg in argv):
        print(USAGE)
        return 0
    if not argv:
        print(USAGE, file=sys.stderr)
        return 2
    results = [check_target(Path(arg)) for arg in argv]
    for result in results:
        _report(result)
    return 0 if all(result.ok for result in results) else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
