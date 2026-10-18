#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Windows ah.exe loads ONNX Runtime at run time and ships the DLL it loads.

Linking pyke's prebuilt static ONNX Runtime made the Windows ah.exe die with
STATUS_ILLEGAL_INSTRUCTION before `main` on CPUs without BMI2: that library
is compiled for AVX2/BMI2 and registers its kernels in static initializers
(resolved issue, in git history: issues/2026-10-11-windows-ah-exe-dies-with-illegal-instruction-on-cpus-without-bmi2.org).
The fix has four parts, and dropping any one of them brings the crash back or
breaks semantic search. This contract pins all four:

1. Both crates that reach `ort` enable `load-dynamic` for Windows targets
   (ah-semantic-index through fastembed's `ort-load-dynamic` and its own
   `ort`, ah-voice through `ort`). Cargo unifies `ort`'s features, so either
   one makes ort-sys link nothing; both are required so a build with only one
   of the features still loads dynamically.
2. Both Windows CLI recipes provision onnxruntime.dll beside ah.exe, after
   cargo builds it, as `just --dry-run` shows (just expands the recipe, so
   this is what actually runs).
3. electron-builder ships onnxruntime.dll, its license and its notices into
   the package's cli/ directory beside ah.exe, for both architectures.
4. The pinned ONNX Runtime is new enough for the API level `ort` is built
   for: `ort` refuses a library whose minor version is below it.

`mutation_suite` applies each regression to copies of the real files and
requires the contract to reject it.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib

import yaml

ROOT = Path(__file__).resolve().parents[1]
SEMANTIC = "crates/ah-semantic-index/Cargo.toml"
VOICE = "crates/ah-voice/Cargo.toml"
JUSTFILE = "Justfile"
BUILDER = "electron-app/electron-builder.yml"
PROVISION = "scripts/provision-onnxruntime-windows.py"
CARGO_LOCK = "Cargo.lock"

RECIPES = {"build-cli-windows-x64": ("x64", "x86_64"), "build-cli-windows-arm64": ("arm64", "aarch64")}
SHIPPED = ("onnxruntime.dll", "onnxruntime-LICENSE.txt", "onnxruntime-ThirdPartyNotices.txt")


class ContractError(Exception):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


@dataclass
class Tree:
    """The files the contract reads, rooted at a real or mutated copy."""

    root: Path

    def text(self, rel: str) -> str:
        return (self.root / rel).read_text(encoding="utf-8")


def windows_deps(manifest: dict) -> dict:
    return manifest.get("target", {}).get("cfg(windows)", {}).get("dependencies", {})


def check_cargo(tree: Tree) -> int:
    """Part 1; returns the ort API level ah-semantic-index builds for."""
    semantic = tomllib.loads(tree.text(SEMANTIC))
    deps = windows_deps(semantic)
    fastembed = deps.get("fastembed", {})
    require(
        "ort-load-dynamic" in fastembed.get("features", []),
        f"{SEMANTIC}: Windows fastembed must enable `ort-load-dynamic`",
    )
    ort = deps.get("ort", {})
    require("load-dynamic" in ort.get("features", []), f"{SEMANTIC}: Windows `ort` must enable `load-dynamic`")
    for dep in ("dep:ort", "dep:libloading"):
        require(
            dep in semantic.get("features", {}).get("fastembed", []),
            f"{SEMANTIC}: the `fastembed` feature must enable `{dep}`, which ensure_loaded uses",
        )
    require(
        "libloading" in deps,
        f"{SEMANTIC}: Windows must depend on libloading: ensure_loaded checks the DLL with it before "
        "ort::init_from, which hangs on a library it cannot load",
    )
    levels = [int(f.removeprefix("api-")) for f in ort.get("features", []) if re.fullmatch(r"api-\d+", f)]
    require(levels, f"{SEMANTIC}: Windows `ort` must name its API level (api-NN), as fastembed's does")

    # The direct `ort` must be the version fastembed resolves, or the explicit
    # load would initialise a second, different ort.
    lock = tomllib.loads(tree.text(CARGO_LOCK))
    locked = sorted({p["version"] for p in lock["package"] if p["name"] == "ort"})
    require(len(locked) == 1, f"{CARGO_LOCK}: expected one `ort` version, found {locked}")
    require(
        ort.get("version", "").lstrip("=") == locked[0],
        f"{SEMANTIC}: Windows `ort` is {ort.get('version')!r} but Cargo.lock resolves {locked[0]}",
    )

    voice = tomllib.loads(tree.text(VOICE))
    voice_ort = windows_deps(voice).get("ort", {})
    require("load-dynamic" in voice_ort.get("features", []), f"{VOICE}: Windows `ort` must enable `load-dynamic`")
    return max(levels)


def check_recipes(tree: Tree) -> None:
    """Part 2, through just's own expansion of each recipe."""
    for recipe, (arch, triple) in RECIPES.items():
        result = subprocess.run(
            ["just", "--justfile", str(tree.root / JUSTFILE), "--working-directory", str(tree.root),
             "--dry-run", recipe],
            capture_output=True,
            text=True,
        )
        require(result.returncode == 0, f"`just --dry-run {recipe}` failed: {result.stderr.strip()}")
        lines = [line.strip() for line in result.stderr.splitlines() if line.strip()]
        build = next((i for i, line in enumerate(lines) if "cargo build" in line), None)
        provision = next((i for i, line in enumerate(lines) if "provision-onnxruntime-windows.py" in line), None)
        require(build is not None, f"{recipe}: runs no `cargo build`")
        require(provision is not None, f"{recipe}: does not provision onnxruntime.dll")
        require(provision > build, f"{recipe}: provisions onnxruntime.dll before cargo builds ah.exe")
        line = lines[provision]
        require(f"--arch {arch}" in line, f"{recipe}: provisions the wrong architecture: {line}")
        require(
            f"target/{triple}-pc-windows-msvc/release" in line,
            f"{recipe}: onnxruntime.dll must land beside ah.exe in target/{triple}-pc-windows-msvc/release: {line}",
        )


def check_builder(tree: Tree) -> None:
    """Part 3."""
    config = yaml.safe_load(tree.text(BUILDER))
    resources = {(r.get("from"), r.get("to")) for r in config["win"]["extraResources"]}
    for _, triple in RECIPES.values():
        for name in SHIPPED:
            pair = (f"../target/{triple}-pc-windows-msvc/release/{name}", f"cli/{name}")
            require(pair in resources, f"{BUILDER}: win.extraResources must ship {pair[0]} as {pair[1]}")


def check_version(tree: Tree, api_level: int) -> None:
    """Part 4."""
    match = re.search(r'^VERSION = "(\d+)\.(\d+)\.(\d+)"', tree.text(PROVISION), re.MULTILINE)
    require(match is not None, f"{PROVISION}: no pinned VERSION")
    major, minor = int(match.group(1)), int(match.group(2))
    require(
        major == 1 and minor >= api_level,
        f"{PROVISION}: ONNX Runtime {match.group(0)} is older than the API level ort is built for (api-{api_level})",
    )


def validate(tree: Tree) -> None:
    api_level = check_cargo(tree)
    check_recipes(tree)
    check_builder(tree)
    check_version(tree, api_level)


FILES = (SEMANTIC, VOICE, JUSTFILE, BUILDER, PROVISION, CARGO_LOCK)


def mutated_tree(tmp: Path, rel: str, old: str, new: str) -> Tree:
    for name in FILES:
        dest = tmp / name
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, dest)
    target = tmp / rel
    text = target.read_text(encoding="utf-8")
    require(old in text, f"mutation source missing in {rel}: {old!r}")
    target.write_text(text.replace(old, new, 1), encoding="utf-8")
    return Tree(tmp)


MUTATIONS = {
    "fastembed-links-statically": (SEMANTIC, 'features = ["ort-load-dynamic"]', "features = []"),
    # The ort feature list is one array element per line (taplo's layout);
    # this drops the `load-dynamic` element of ah-semantic-index's Windows ort.
    "semantic-ort-links-statically": (SEMANTIC, '  "load-dynamic",\n', ""),
    "explicit-load-dropped": (SEMANTIC, '"dep:libloading", "dep:ort"]', '"dep:libloading"]'),
    "precheck-dropped": (SEMANTIC, '"dep:fastembed", "dep:libloading",', '"dep:fastembed",'),
    "voice-links-statically": (VOICE, 'features = ["load-dynamic"]', "features = []"),
    "x64-not-provisioned": (JUSTFILE, "provision-onnxruntime-windows.py\" --arch x64", "true\" --arch x64"),
    "arm64-wrong-arch": (JUSTFILE, 'provision-onnxruntime-windows.py" --arch arm64', 'provision-onnxruntime-windows.py" --arch x64'),
    "x64-dll-not-shipped": (BUILDER, "to: cli/onnxruntime.dll", "to: cli/onnx-runtime.dll"),
    "license-not-shipped": (BUILDER, "to: cli/onnxruntime-LICENSE.txt", "to: cli/LICENSE-ort.txt"),
    "runtime-too-old": (PROVISION, 'VERSION = "1.24.2"', 'VERSION = "1.22.0"'),
}


def mutation_suite() -> int:
    survivors = []
    for name, (rel, old, new) in MUTATIONS.items():
        with tempfile.TemporaryDirectory(prefix="ort-dynamic-contract-") as tmp:
            tree = mutated_tree(Path(tmp), rel, old, new)
            try:
                validate(tree)
            except ContractError:
                continue
            survivors.append(name)
    require(not survivors, f"mutation(s) accepted: {survivors}")
    return len(MUTATIONS)


def main() -> int:
    if shutil.which("just") is None:
        print("just is required (enter the dev shell)", file=sys.stderr)
        return 1
    try:
        validate(Tree(ROOT))
        rejected = mutation_suite()
    except ContractError as error:
        print(f"windows onnxruntime dynamic contract failed: {error}", file=sys.stderr)
        return 1
    print(f"Windows ah.exe loads ONNX Runtime at run time and ships it; {rejected} negative mutations rejected")
    return 0


if __name__ == "__main__":
    sys.exit(main())
