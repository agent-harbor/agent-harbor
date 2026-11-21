#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Stage the Node.js packages ah-lib's compiled scripts load at run time.

`ah exec` runs `node <ah-lib>/dist/workflows/<name>.js` (and the loops under
`dist/loops/`). Those scripts `require()` the SDK packages
(`@agent-harbor/workflow-sdk`, `@agent-harbor/sdk`,
`@agent-harbor/milestones-file`) and, through them, registry packages such as
`commander`. In a checkout Node finds them in the workspace's node_modules.
An installed app has no such tree, so a packaged `ah exec implement` failed
with "Cannot find module '@agent-harbor/workflow-sdk'"
(resolved issue, in git history: issues/2026-11-20-the-dmg-ships-ah-lib-workflows-without-their-node-
dependencies.org).

This writes DEST/node_modules holding that closure, which the Electron
bundles ship as `ah-lib/node_modules` (electron-builder.yml), the first
node_modules Node's lookup reaches from `ah-lib/dist/...`
(https://nodejs.org/api/modules.html#loading-from-node_modules-folders):

- The packages the compiled scripts name: every bare `require("x")`,
  `import ... from "x"`, `import "x"` and `import("x")` specifier under
  ah-lib/dist, Node's built-in modules excepted.
- Then each staged package's `dependencies` and `optionalDependencies`,
  resolved from the package's real location the way Node would.
- A workspace package (yarn links it from node_modules into the checkout)
  ships its package.json and built `dist/`, which `just build-loop-driver`
  produces. A registry package is copied whole, without its own
  node_modules, whose packages are staged beside it.
- The tree is flat. Two different copies of one package name cannot share
  it, so that is refused rather than resolved silently to the wrong one.

DEST/manifest.json lists the staged packages and is written last. The
Electron `beforePack` hook checks for it
(electron-app/scripts/check-ah-lib-runtime.mjs).

Usage:
  scripts/stage-ah-lib-runtime.py [--repo .] --dest target/ah-lib-runtime
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

SPECIFIER = re.compile(
    r"""(?:\brequire\s*\(\s*|\bimport\s*\(\s*|\bfrom\s+|\bimport\s+)(["'])(?P<spec>[^"'\s]+)\1"""
)
SCRIPT_SUFFIXES = (".js", ".cjs", ".mjs")
DEPENDENCY_FIELDS = ("dependencies", "optionalDependencies")


class StageError(Exception):
    pass


def node_builtins() -> frozenset[str]:
    """Node's built-in module names, from the Node.js that runs ah-lib."""
    try:
        listed = subprocess.run(
            ["node", "-p", "JSON.stringify(require('module').builtinModules)"],
            capture_output=True,
            text=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        raise StageError(f"cannot list Node.js built-in modules with `node`: {error}") from error
    return frozenset(json.loads(listed))


def package_name(specifier: str) -> str | None:
    """The package a bare specifier names; None for relative, absolute and node: ones."""
    if specifier.startswith((".", "/", "node:")) or ":" in specifier:
        return None
    parts = specifier.split("/")
    if specifier.startswith("@"):
        return "/".join(parts[:2]) if len(parts) >= 2 else None
    return parts[0]


def referenced_packages(dist: Path, builtins: frozenset[str]) -> dict[str, Path]:
    """Package name -> the first script under `dist` that names it."""
    found: dict[str, Path] = {}
    for script in sorted(dist.rglob("*")):
        if not script.is_file() or script.suffix not in SCRIPT_SUFFIXES:
            continue
        for match in SPECIFIER.finditer(script.read_text(errors="replace")):
            name = package_name(match.group("spec"))
            if name and name not in builtins and name.split("/")[0] not in builtins:
                found.setdefault(name, script)
    return found


def resolve(name: str, start: Path) -> Path | None:
    """Node's node_modules lookup for `name` from directory `start`: the
    package's real directory, or None."""
    for directory in (start, *start.parents):
        if directory.name == "node_modules":
            continue
        candidate = directory / "node_modules" / name
        if (candidate / "package.json").is_file():
            return candidate.resolve()
    return None


def is_workspace_package(real: Path) -> bool:
    return "node_modules" not in real.parts


def copy_package(name: str, real: Path, target: Path) -> None:
    if is_workspace_package(real):
        if not (real / "dist").is_dir():
            raise StageError(
                f"workspace package {name!r} ({real}) has no dist/: run `just build-loop-driver`"
            )
        target.mkdir(parents=True)
        shutil.copy2(real / "package.json", target / "package.json")
        shutil.copytree(real / "dist", target / "dist")
    else:
        shutil.copytree(real, target, ignore=shutil.ignore_patterns("node_modules"))


def stage(repo: Path, dest: Path) -> list[str]:
    dist = repo / "ah-lib" / "dist"
    if not (dist / "workflows").is_dir():
        raise StageError(f"{dist} has no compiled workflows: run `just build-loop-driver`")
    builtins = node_builtins()

    # name -> real directory; a queue of (name, directory to resolve from, who needs it).
    staged: dict[str, Path] = {}
    queue = [(name, script.parent, str(script.relative_to(repo))) for name, script in referenced_packages(dist, builtins).items()]
    while queue:
        name, start, needed_by = queue.pop(0)
        real = resolve(name, start)
        if real is None:
            raise StageError(f"cannot resolve {name!r} (needed by {needed_by}) from {start}")
        if name in staged:
            if staged[name] != real:
                raise StageError(
                    f"two copies of {name!r} are needed ({staged[name]} and {real}, the latter "
                    f"by {needed_by}); a flat node_modules can hold only one"
                )
            continue
        staged[name] = real
        manifest = json.loads((real / "package.json").read_text())
        for field in DEPENDENCY_FIELDS:
            for dependency in manifest.get(field) or {}:
                if field == "optionalDependencies" and resolve(dependency, real) is None:
                    continue
                queue.append((dependency, real, name))

    # Build beside DEST and swap it in, so a failure never leaves a partial tree.
    work = dest.with_name(dest.name + ".partial")
    shutil.rmtree(work, ignore_errors=True)
    for name, real in sorted(staged.items()):
        copy_package(name, real, work / "node_modules" / name)
    (work / "node_modules").mkdir(parents=True, exist_ok=True)
    names = sorted(staged)
    (work / "manifest.json").write_text(json.dumps({"packages": names}, indent=2) + "\n")
    shutil.rmtree(dest, ignore_errors=True)
    os.replace(work, dest)
    return names


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--dest", type=Path, required=True)
    args = parser.parse_args(argv)
    try:
        names = stage(args.repo.resolve(), args.dest.resolve())
    except (StageError, OSError, ValueError) as error:
        print(f"stage-ah-lib-runtime: {error}", file=sys.stderr)
        return 1
    print(f"Staged {len(names)} packages for ah-lib in {args.dest}/node_modules: {', '.join(names)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
