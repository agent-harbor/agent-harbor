#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Self-test for the `sandbox-crates-musl` pre-push hook's trigger.

The hook (scripts/hooks/check-sandbox-musl.sh, `.pre-commit-config.yaml`)
builds the Nix check `checks.<arch>-linux.sandbox-crates-musl`, but only when
a push touches one of the files its `files` pattern names. That pattern is a
hand-written list of crate directories, and it goes stale as soon as a gated
crate gains a workspace dependency. This test recomputes what the pattern must
cover and fails, naming the gap, when it does not:

* every workspace crate in the dependency closure of the crates the check
  builds (normal, build and optional dependencies, which the check's default
  features enable), plus the dev-dependency closure of the crates whose tests
  it runs. The gated and tested crates are read from the check itself (its
  `cargoBuildFlags` and `cargoTestFlags` in nix/packages.nix), so the two
  lists cannot drift apart either;
* the build inputs that are not crates: the lockfile, the workspace manifest,
  the Cargo configuration (`.cargo/config.toml`, rustflags), the toolchain
  file, the flake and its lock, the Nix files the check is defined in, and
  the hook script.

No mocks: it reads this repository's real configuration and runs the real
`cargo metadata --no-deps`. The negative tests remove one entry from the real
pattern and require the check to name it.
"""

from __future__ import annotations

import json
import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HOOK_ID = "sandbox-crates-musl"
CHECK_NAME = "sandbox-crates-musl"

# Non-crate inputs of the check that must trigger the hook.
REQUIRED_FILES = (
    "Cargo.lock",
    "Cargo.toml",
    ".cargo/config.toml",
    "rust-toolchain.toml",
    "flake.nix",
    "flake.lock",
    "nix/packages.nix",
    "nix/workspace-rust-platform.nix",
    "scripts/hooks/check-sandbox-musl.sh",
)


def hook_pattern(config_text: str) -> str:
    """The `files` regex of the hook `HOOK_ID` in `.pre-commit-config.yaml`
    text. Parsed by lines, so the test needs no YAML library."""
    lines = config_text.splitlines()
    for index, line in enumerate(lines):
        if line.strip() == f"- id: {HOOK_ID}":
            for following in lines[index + 1 :]:
                stripped = following.strip()
                if stripped.startswith("- id:"):
                    break
                if stripped.startswith("files:"):
                    return stripped[len("files:") :].strip()
            raise AssertionError(f"hook {HOOK_ID} has no files pattern")
    raise AssertionError(f"no hook {HOOK_ID} in .pre-commit-config.yaml")


def check_packages(nix_text: str) -> tuple[list[str], list[str]]:
    """The `--package` names in the check's `cargoBuildFlags` and
    `cargoTestFlags` (nix/packages.nix)."""
    start = nix_text.find(f"{CHECK_NAME} = ")
    if start < 0:
        raise AssertionError(f"no check {CHECK_NAME} in nix/packages.nix")
    block = nix_text[start:]
    block = block[: block.find("\n        };\n") + 1]

    def flags(name: str) -> list[str]:
        match = re.search(name + r" = \[(.*?)\];", block, re.S)
        if not match:
            raise AssertionError(f"check {CHECK_NAME} has no {name}")
        words = re.findall(r'"([^"]+)"', match.group(1))
        return [words[i + 1] for i, word in enumerate(words) if word == "--package"]

    return flags("cargoBuildFlags"), flags("cargoTestFlags")


def workspace_packages() -> dict[str, dict]:
    """Workspace members by name, from `cargo metadata --no-deps`."""
    result = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked", "--offline"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        first = (result.stderr.strip().splitlines() or ["no output"])[-1]
        raise AssertionError(
            f"cargo metadata failed ({first}); a checkout without the platform "
            "submodule needs `git submodule update --init platform`"
        )
    return {package["name"]: package for package in json.loads(result.stdout)["packages"]}


def closure(packages: dict[str, dict], built: list[str], tested: list[str]) -> set[str]:
    """Workspace crates the check compiles: what `built` reaches through
    normal, build and optional dependencies, and what `tested` reaches
    through dev-dependencies, transitively."""
    seen: set[str] = set()
    pending = list(built) + list(tested)
    for name in tested:
        pending += [
            dependency["name"]
            for dependency in packages[name]["dependencies"]
            if dependency.get("kind") == "dev" and dependency.get("path")
        ]
    while pending:
        name = pending.pop()
        if name in seen or name not in packages:
            continue
        seen.add(name)
        pending += [
            dependency["name"]
            for dependency in packages[name]["dependencies"]
            if dependency.get("path") and dependency.get("kind") in (None, "build")
        ]
    return seen


def crate_dir(package: dict) -> str:
    """The package's directory, relative to the repository, with a slash."""
    return Path(package["manifest_path"]).parent.relative_to(ROOT).as_posix() + "/"


def uncovered(pattern: str, packages: dict[str, dict], crates: set[str]) -> list[str]:
    """Crate directories and required files the pattern does not match."""
    regex = re.compile(pattern)
    missing = [
        f"{name} ({crate_dir(packages[name])})"
        for name in sorted(crates)
        if not regex.search(crate_dir(packages[name]) + "src/lib.rs")
    ]
    missing += [path for path in REQUIRED_FILES if not regex.search(path)]
    return missing


class SandboxMuslTriggerTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.pattern = hook_pattern((ROOT / ".pre-commit-config.yaml").read_text())
        cls.built, cls.tested = check_packages((ROOT / "nix" / "packages.nix").read_text())
        cls.packages = workspace_packages()
        cls.crates = closure(cls.packages, cls.built, cls.tested)

    def test_the_check_names_the_gated_crates(self) -> None:
        # A parse that found nothing would make every other test pass vacuously.
        self.assertIn("sandbox-fs", self.built)
        self.assertIn("sandbox-core", self.built)
        self.assertTrue(set(self.tested) <= set(self.built), self.tested)
        self.assertTrue(set(self.built) <= self.crates)

    def test_the_pattern_covers_the_whole_closure_and_the_build_inputs(self) -> None:
        missing = uncovered(self.pattern, self.packages, self.crates)
        self.assertEqual(
            missing,
            [],
            "the sandbox-crates-musl hook's `files` pattern in .pre-commit-config.yaml "
            f"misses: {', '.join(missing)}",
        )

    def test_a_crate_dropped_from_the_pattern_is_reported(self) -> None:
        # The real pattern with one alternative removed, as an edit would do.
        mutated = self.pattern.replace("sbx-helper|", "", 1)
        self.assertNotEqual(mutated, self.pattern, "sbx-helper is no longer in the pattern")
        self.assertIn(
            f"sbx-helper ({crate_dir(self.packages['sbx-helper'])})",
            uncovered(mutated, self.packages, self.crates),
        )

    def test_a_dropped_build_input_is_reported(self) -> None:
        mutated = self.pattern.replace(r"|flake\.nix$", "", 1)
        self.assertNotEqual(mutated, self.pattern, "flake.nix is no longer in the pattern")
        self.assertIn("flake.nix", uncovered(mutated, self.packages, self.crates))

    def test_a_crate_outside_the_closure_does_not_trigger(self) -> None:
        # ah-cli builds on the sandbox crates but is not built by the check.
        self.assertNotIn("ah-cli", self.crates)
        self.assertIsNone(re.search(self.pattern, "crates/ah-cli/src/sandbox.rs"))


def check_source(nix_text: str) -> str:
    """The `src` the check is built from (nix/packages.nix)."""
    start = nix_text.find(f"{CHECK_NAME} = ")
    if start < 0:
        raise AssertionError(f"no check {CHECK_NAME} in nix/packages.nix")
    block = nix_text[start:]
    block = block[: block.find("\n        };\n") + 1]
    match = re.search(r"^\s*src = ([A-Za-z0-9_]+);", block, re.M)
    if not match:
        raise AssertionError(f"check {CHECK_NAME} has no plain `src = <name>;`")
    return match.group(1)


class SandboxMuslSourceTest(unittest.TestCase):
    """The check builds from the Rust sources alone (specs/Agents-Branch-Gates.md
    AGG-AREQ1): none of its crates embeds the WebUI bundle, and with the bundle
    overlaid every WebUI landing rebuilt it behind a Yarn and Vite build.
    scripts/test_sandbox_musl_source.py checks the same on the evaluated
    derivation closure; this reads the Nix text, so it runs at every commit
    that touches nix/packages.nix."""

    def test_the_check_is_built_without_the_webui_bundle(self) -> None:
        self.assertEqual(check_source((ROOT / "nix" / "packages.nix").read_text()), "rustWorkspaceSourceWithoutWebui")

    def test_a_source_with_the_bundle_is_reported(self) -> None:
        text = (ROOT / "nix" / "packages.nix").read_text()
        mutated = text.replace("src = rustWorkspaceSourceWithoutWebui;", "src = rustWorkspaceSource;", 1)
        self.assertNotEqual(mutated, text)
        self.assertEqual(check_source(mutated), "rustWorkspaceSource")


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False).result.wasSuccessful() else 1)
