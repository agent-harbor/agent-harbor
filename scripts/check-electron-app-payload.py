#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Check that an Electron app payload holds every file its main process loads.

The main process (`dist-electron/index.js`) loads its preload scripts and the
onboarding and Health renderers from paths relative to its own directory. A
build that does not produce one of them still yields an app that starts, and
the defect shows only at run time: on 2026-11-05 the Nix-built macOS app had
no `renderer/preload.mjs`, so the main window had no `window.electronAPI` and
DevTools reported "Unable to load preload script"
(issues/2026-11-05-the-packaged-macos-app-has-no-preload-scripts.org).

`electron-app/bundle-files.json` lists those files. This script checks, for a
`dist-electron` directory or a finished `.app` bundle, that

* every listed file exists and is not empty;
* every local `src`/`href` of a listed HTML file exists (Vite writes
  `./assets/<name>.js` for the renderers loaded from `file://`);
* every listed preload is one self-contained script: an Electron preload in a
  sandboxed renderer can `require` only `electron` and a few built-ins, so a
  preload split into chunks, or emitted as an ES module, fails to load
  (https://www.electronjs.org/docs/latest/tutorial/sandbox#preload-scripts);
* for a `.app`, `Contents/Resources/app/package.json` names the checked
  `index.js` as its `main`.

Usage:

    check-electron-app-payload.py --dist-electron electron-app/dist-electron
    check-electron-app-payload.py --app "/Applications/Agent Harbor.app"

Exit status 0 when the payload is complete, 1 with one line per problem
otherwise, 2 for a usage error.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass
from pathlib import Path

DEFAULT_MANIFEST = Path(__file__).resolve().parent.parent / "electron-app" / "bundle-files.json"

# Where electron-builder and scripts/assemble-macos-app.py put the payload.
APP_PAYLOAD = Path("Contents") / "Resources" / "app"

# `src="..."` / `href="..."` in Vite's HTML output.
_HTML_REF = re.compile(r"""\b(?:src|href)\s*=\s*["']([^"']+)["']""", re.IGNORECASE)
# A reference that is not a file of the payload: a URL with a scheme
# (`https:`, `data:`), a protocol-relative URL or a fragment.
_EXTERNAL_REF = re.compile(r"^(?:[a-zA-Z][a-zA-Z0-9+.-]*:|//|#)")
# A preload that loads another file of the payload, or is an ES module.
_PRELOAD_RELATIVE_REQUIRE = re.compile(r"""\brequire\(\s*["']\.{1,2}/""")
_PRELOAD_ESM = re.compile(r"""^\s*(?:import\s[^(]|export\s)""", re.MULTILINE)

# `join(__dirname, <arguments>)` in the main process's TypeScript sources.
_DIRNAME_JOIN = re.compile(r"join\(\s*__dirname\s*,\s*([^)]*?)\s*\)", re.DOTALL)


class ManifestError(Exception):
    """The manifest is missing or malformed."""


@dataclass(frozen=True)
class Manifest:
    files: tuple[str, ...]
    preloads: tuple[str, ...]
    not_packaged: dict[str, str]

    @classmethod
    def load(cls, path: Path) -> Manifest:
        try:
            data = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError) as exc:
            raise ManifestError(f"cannot read {path}: {exc}") from exc
        files = data.get("files")
        preloads = data.get("preloads", [])
        not_packaged = data.get("notPackaged", {})
        if not isinstance(files, list) or not all(isinstance(f, str) and f for f in files):
            raise ManifestError(f"{path}: `files` must be a list of paths")
        if not isinstance(preloads, list) or not set(preloads) <= set(files):
            raise ManifestError(f"{path}: `preloads` must be a subset of `files`")
        if not isinstance(not_packaged, dict) or not all(
            isinstance(v, str) and v for v in not_packaged.values()
        ):
            raise ManifestError(f"{path}: `notPackaged` must map arguments to reasons")
        for rel in files:
            if Path(rel).is_absolute() or ".." in Path(rel).parts:
                raise ManifestError(f"{path}: not a path inside dist-electron: {rel!r}")
        return cls(tuple(files), tuple(preloads), dict(not_packaged))


def _check_html(html: Path, root: Path) -> list[str]:
    problems = []
    for ref in _HTML_REF.findall(html.read_text(errors="replace")):
        if _EXTERNAL_REF.match(ref):
            continue
        if ref.startswith("/"):
            # From file:// a root-relative URL resolves against the filesystem
            # root, not the payload: Vite needs `base: './'` for these pages.
            problems.append(f"{html.relative_to(root)}: root-relative reference {ref!r}")
            continue
        target = (html.parent / ref.split("?", 1)[0].split("#", 1)[0]).resolve()
        if not target.is_file():
            problems.append(f"{html.relative_to(root)}: references missing {ref!r}")
    return problems


def _check_preload(preload: Path, root: Path) -> list[str]:
    text = preload.read_text(errors="replace")
    problems = []
    if _PRELOAD_RELATIVE_REQUIRE.search(text):
        problems.append(f"{preload.relative_to(root)}: requires another payload file (a split preload)")
    if _PRELOAD_ESM.search(text):
        problems.append(f"{preload.relative_to(root)}: is an ES module (a sandboxed preload must be CommonJS)")
    return problems


def check_dist_electron(dist: Path, manifest: Manifest) -> list[str]:
    """Problems with the `dist-electron` directory `dist`; empty when complete."""
    if not dist.is_dir():
        return [f"not a directory: {dist}"]
    problems = []
    for rel in manifest.files:
        path = dist / rel
        if not path.is_file():
            problems.append(f"missing: {rel}")
            continue
        if path.stat().st_size == 0:
            problems.append(f"empty: {rel}")
            continue
        if path.suffix == ".html":
            problems.extend(_check_html(path, dist))
        if rel in manifest.preloads:
            problems.extend(_check_preload(path, dist))
    return problems


def check_app(app: Path, manifest: Manifest) -> list[str]:
    """Problems with the payload of the `.app` bundle `app`; empty when complete."""
    payload = app / APP_PAYLOAD
    package_json = payload / "package.json"
    try:
        main = json.loads(package_json.read_text()).get("main")
    except (OSError, json.JSONDecodeError) as exc:
        return [f"cannot read {package_json}: {exc}"]
    problems = []
    if main != "dist-electron/index.js":
        problems.append(f"{package_json}: main is {main!r}, expected 'dist-electron/index.js'")
    return problems + check_dist_electron(payload / "dist-electron", manifest)


def dirname_join_arguments(sources: Path) -> dict[str, list[str]]:
    """Every `join(__dirname, ...)` argument list in `sources`, by file.

    Test files (`__tests__/`) are skipped. The arguments are normalised to
    single-quoted strings separated by ", ", the form the manifest uses.
    """
    found: dict[str, list[str]] = {}
    for source in sorted(sources.rglob("*.ts")):
        if "__tests__" in source.parts:
            continue
        for match in _DIRNAME_JOIN.finditer(source.read_text()):
            args = [a.strip().replace('"', "'") for a in match.group(1).split(",") if a.strip()]
            found.setdefault(", ".join(args), []).append(str(source.relative_to(sources)))
    return found


def unlisted_dirname_joins(sources: Path, manifest: Manifest) -> list[str]:
    """`join(__dirname, ...)` paths in `sources` the manifest does not account for."""
    listed = {f"'{rel}'" for rel in manifest.files} | set(manifest.not_packaged)
    return [
        f"{', '.join(files)}: join(__dirname, {args}) is not in the manifest"
        for args, files in dirname_join_arguments(sources).items()
        if args not in listed
    ]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("--dist-electron", type=Path, help="a built dist-electron directory")
    target.add_argument("--app", type=Path, help="a finished .app bundle")
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    args = parser.parse_args(argv)
    try:
        manifest = Manifest.load(args.manifest)
    except ManifestError as exc:
        print(f"check-electron-app-payload: {exc}", file=sys.stderr)
        return 2
    if args.app is not None:
        problems = check_app(args.app, manifest)
        subject = args.app
    else:
        problems = check_dist_electron(args.dist_electron, manifest)
        subject = args.dist_electron
    for problem in problems:
        print(f"check-electron-app-payload: {problem}", file=sys.stderr)
    if problems:
        print(f"check-electron-app-payload: {subject} is incomplete", file=sys.stderr)
        return 1
    print(f"check-electron-app-payload: {subject}: {len(manifest.files)} files present")
    return 0


if __name__ == "__main__":
    sys.exit(main())
