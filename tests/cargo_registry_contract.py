#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for the workspace Rust archive-fetching policy."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ROOT / "nix/packages.nix"
LOCK_POLICY = ROOT / "nix/workspace-cargo-lock.nix"
RUST_PLATFORM = ROOT / "nix/workspace-rust-platform.nix"
WORKSPACE_LOCK = ROOT / "Cargo.lock"
FLAKE_LOCK = ROOT / "flake.lock"
JUSTFILE = ROOT / "Justfile"
CI_WORKFLOW = ROOT / ".github/workflows/ci.yml"

CRATE_NAME = "dockerfile-parser"
CRATE_VERSION = "0.9.0"
CRATE_CHECKSUM = "aa53f9cb1532d7d7c19e269848ede84d7c80d59264c658469f0051a1d88c2780"
REGISTRY_INDEX = "https://github.com/rust-lang/crates.io-index"
API_PREFIX = "https://crates.io/api/v1/crates/"
STATIC_PREFIX = "https://static.crates.io/crates/"
API_URL = f"{API_PREFIX}{CRATE_NAME}/{CRATE_VERSION}/download"
STATIC_URL = f"{STATIC_PREFIX}{CRATE_NAME}/{CRATE_VERSION}/download"
PASSTHROUGH_URL = "https://example.invalid/not-a-crates-io-api/archive.tar.gz"
PROBE_CHECKSUM = "11" * 32
PROBE_PLATFORMS = ["x86_64-linux", "aarch64-darwin"]

EXPECTED_GIT_HASHES = {
    "agent-client-protocol-0.4.7": "sha256-KL9+U1xbyfPHu7yrTi5KrCu/dLwZdqg/N27tpeFndVE=",
    "detours-rs-0.2.0": "sha256-q3imMpjXKVRw17mzYB4s0lBtZpFwfoU5GobQdGNZJRs=",
    "fuser-0.16.0": "sha256-zZplfN9wwBaxrwhrUmDR8RarW7fFpopvMdyv5GCowNY=",
    "sqlx-core-0.8.0": "sha256-DmsUTGfKKF4rSQEJwfGQriKRT+0Lh8vlS6w/hGBJlcM=",
    "tui-textarea-0.7.0": "sha256-2FQHtQ35Mgw8tMTUNq8rEBgPzIUYLhxx6wZGG0zjvdc=",
    "vt100-0.16.2": "sha256-BjcSXGw2Xc1QTB1uU9a2IsWdpoQBSjGt2dJLkm4t2ZE=",
    "winfsp-sys-0.12.1+winfsp-2.1": "sha256-VOLbODev2ccxklcip7uWycs9Uaqr7D/tXl45ipUliH0=",
}
SQLX_CORE_REV = "9227e4d9665a4975121b578a5ed4cb981a1e2c04"
SQLX_CORE_SOURCE = (
    "git+https://github.com/agent-harbor/sqlx?"
    f"branch=v0.8.0-numidle-fix-3645#{SQLX_CORE_REV}"
)
# The fork branch name never changes across repins, so the revision and the Nix
# fixed-output hash are the ONLY things that distinguish an accepted pin from a
# silent revert. Every superseded pin therefore stays an explicit negative case;
# a newer repin adds to this list, it never replaces an entry.
#
# 228b8d33 -- the pre-166 revision, kept from the original OT8 control.
# 166dbaa9 -- the revision this repin replaces. It still carries the
#             `Pool::close()` late-return defect that
#             crates/ah-admin-api/tests/pool_close_pg.rs reproduces against a
#             real PostgreSQL, so restoring it is a correctness regression and
#             must never satisfy this contract.
OLD_SQLX_CORE_REVS = (
    "228b8d33549011d98ccbf1358617d68791efff17",
    "166dbaa99d0609daa94982d5d775de5bad6f4aab",
)
OLD_SQLX_CORE_SOURCES = tuple(
    SQLX_CORE_SOURCE.replace(SQLX_CORE_REV, revision)
    for revision in OLD_SQLX_CORE_REVS
)
# The Nix fixed-output hash each superseded revision was pinned with, in the
# same order. Each was the accepted value for its own revision, which is exactly
# why a stale one must be rejected rather than tolerated.
OLD_SQLX_CORE_HASHES = (
    "sha256-HRYwLdNfuRoaQJrXlKZyvjV5aK+LD0ffhxrT2Bu/tvM=",
    "sha256-GmLTMuzyKi4WZprNoF/ma/UE63IMUsCELYCEb6A6ujk=",
)


class ContractError(RuntimeError):
    """The workspace Rust archive policy stopped satisfying its contract."""


@dataclass(frozen=True)
class SourceFiles:
    """All source documents that connect the policy to packages and CI."""

    packages: str
    cargo_lock: str
    lock_policy: str
    rust_platform: str
    justfile: str
    workflow: str


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def repository_sources() -> SourceFiles:
    return SourceFiles(
        packages=read(PACKAGES),
        cargo_lock=read(WORKSPACE_LOCK),
        lock_policy=read(LOCK_POLICY),
        rust_platform=read(RUST_PLATFORM),
        justfile=read(JUSTFILE),
        workflow=read(CI_WORKFLOW),
    )


def replace_once(source: str, old: str, new: str, mutation: str) -> str:
    require(source.count(old) == 1, f"{mutation} mutation fixture is not unique")
    return source.replace(old, new, 1)


def validate_source_contract(sources: SourceFiles) -> None:
    """Require the exact shared builder at all existing Rust consumers."""

    packages = sources.packages
    native_build = re.compile(r"workspaceRustPlatform\.buildRustPackage\s+rec\s*\{")
    static_build = re.compile(
        r"workspaceStaticRustPlatform\.buildRustPackage\s+rec\s*\{"
    )
    build_starts = sorted(
        match.start()
        for pattern in (native_build, static_build)
        for match in pattern.finditer(packages)
    )
    require(len(native_build.findall(packages)) == 16, "native builder count changed")
    require(len(static_build.findall(packages)) == 5, "static builder count changed")
    require(
        len(build_starts) == 21,
        "nix/packages.nix must retain exactly 21 workspace Rust packages",
    )
    require(
        "pkgs.rustPlatform.buildRustPackage" not in packages
        and "staticPkgs.rustPlatform.buildRustPackage" not in packages,
        "a Rust package bypasses the workspace builder",
    )
    require(
        packages.count("cargoLock = workspaceCargoLock;") == 21
        and packages.count("cargoLock =") == 21,
        "all 21 Rust packages must use only the shared Cargo.lock policy",
    )
    for index, start in enumerate(build_starts):
        end = (
            build_starts[index + 1] if index + 1 < len(build_starts) else len(packages)
        )
        require(
            packages[start:end].count("cargoLock = workspaceCargoLock;") == 1,
            f"workspace Rust package {index + 1} must use the lock policy once",
        )

    require(
        packages.count("workspaceCargoLock = import ./workspace-cargo-lock.nix {") == 1,
        "packages must import the workspace lock policy exactly once",
    )
    native_platform = """workspaceRustPlatform = import ./workspace-rust-platform.nix {
        inherit lib;
        inherit (pkgs) rustPlatform fetchurl;
      };"""
    static_platform = """workspaceStaticRustPlatform = import ./workspace-rust-platform.nix {
        inherit lib;
        inherit (pkgs.pkgsStatic) rustPlatform;
        inherit (pkgs.pkgsStatic.buildPackages) fetchurl;
      };"""
    require(
        packages.count(native_platform) == 1,
        "packages must inject the native Rust platform and native fetchurl exactly once",
    )
    require(
        packages.count(static_platform) == 1,
        "packages must inject the static Rust platform and its build-platform fetchurl exactly once",
    )
    require(
        packages.count("lockFile = ../Cargo.lock;") == 1
        and packages.count("outputHashes = gitDepHashes;") == 1,
        "workspace policy must preserve Cargo.lock and all git output hashes",
    )
    git_hash_block = re.search(
        r"gitDepHashes = \{(?P<body>.*?)\n\s*\};\n\n\s*# Keep all workspace",
        packages,
        re.DOTALL,
    )
    require(git_hash_block is not None, "git dependency hash block is missing")
    parsed_hashes = dict(
        re.findall(r'"([^"]+)"\s*=\s*"([^"]+)";', git_hash_block.group("body"))
    )
    require(
        parsed_hashes == EXPECTED_GIT_HASHES,
        "the exact seven workspace git output hashes changed",
    )

    # The SQLx fixed-output hash belongs to this exact Cargo Git revision.
    # A hash-only oracle would accept an older lock while still compiling the
    # minimal crates.io fixture below, which has no SQLx dependency.
    locked_packages = tomllib.loads(sources.cargo_lock).get("package")
    require(
        isinstance(locked_packages, list), "workspace Cargo.lock packages are missing"
    )
    sqlx_core = [
        package
        for package in locked_packages
        if isinstance(package, dict)
        and package.get("name") == "sqlx-core"
        and package.get("version") == "0.8.0"
    ]
    require(
        len(sqlx_core) == 1 and sqlx_core[0].get("source") == SQLX_CORE_SOURCE,
        "Cargo.lock SQLx core must use the exact accepted Git revision",
    )

    lock_policy = sources.lock_policy
    require(
        lock_policy.count("inherit lockFile outputHashes;") == 1,
        "lock policy must preserve its lock file and git hashes",
    )
    require(
        re.search(r"\bextraRegistries\s*=", lock_policy) is None,
        "lock policy must not define alternate Cargo registries",
    )

    helper = sources.rust_platform
    require(
        helper.count(f'cratesIoApiPrefix = "{API_PREFIX}";') == 1
        and helper.count(f'cratesIoStaticPrefix = "{STATIC_PREFIX}";') == 1,
        "workspace builder must pin the exact API and static URL prefixes",
    )
    require(
        helper.count("if lib.hasPrefix cratesIoApiPrefix url then") == 1
        and helper.count(
            "cratesIoStaticPrefix + lib.removePrefix cratesIoApiPrefix url"
        )
        == 1,
        "workspace builder must perform only the exact-prefix URL rewrite",
    )
    require(
        helper.count("fetchurl (") == 1
        and helper.count("args\n      // lib.optionalAttrs (args ? url)") == 1
        and helper.count("lib.optionalAttrs (args ? urls)") == 1,
        "workspace fetchurl wrapper must preserve args and singular/plural URLs",
    )
    require(
        helper.count("rustPlatform.importCargoLock.override {") == 1
        and helper.count("fetchurl = workspaceFetchurl;") == 1,
        "workspace policy must override only importCargoLock's fetchurl",
    )
    require(
        helper.count("rustPlatform.buildRustPackage.override") == 1
        and helper.count("inherit importCargoLock;") == 1,
        "workspace builder must inject its importer into buildRustPackage",
    )
    require(
        re.search(r"\bextraRegistries\s*=", helper) is None,
        "workspace builder must not restore an alternate Cargo registry",
    )

    require(
        "test-cargo-registry-contract:" in sources.justfile
        and 'tests/cargo-registry-contract-test"' in sources.justfile,
        "Justfile must expose the executable Cargo registry contract",
    )
    require(
        sources.workflow.count("run: just test-cargo-registry-contract") == 1,
        "required lint CI must run the Cargo registry contract exactly once",
    )


def require_source_mutations_rejected(sources: SourceFiles) -> int:
    """Prove wiring, old-registry, and CI-disconnection mutants all fail."""

    old_registry = replace_once(
        sources.lock_policy,
        "  inherit lockFile outputHashes;\n",
        "  inherit lockFile outputHashes;\n"
        "  extraRegistries = {\n"
        f'    "{REGISTRY_INDEX}" = "{STATIC_PREFIX.removesuffix("/")}";\n'
        "  };\n",
        "extraRegistries",
    )
    native_bypass = replace_once(
        sources.packages,
        "ah-binary-unwrapped = workspaceRustPlatform.buildRustPackage rec {",
        "ah-binary-unwrapped = pkgs.rustPlatform.buildRustPackage rec {",
        "native builder bypass",
    )
    static_bypass = replace_once(
        sources.packages,
        "workspaceStaticRustPlatform.buildRustPackage rec {\n"
        '          pname = "agentharborfs-fuse-musl";',
        "staticPkgs.rustPlatform.buildRustPackage rec {\n"
        '          pname = "agentharborfs-fuse-musl";',
        "static builder bypass",
    )
    static_fetchurl_bypass = replace_once(
        sources.packages,
        "        inherit (pkgs.pkgsStatic.buildPackages) fetchurl;",
        "        inherit (pkgs) fetchurl;",
        "static fetchurl bypass",
    )
    just_disconnected = replace_once(
        sources.justfile,
        '    @"{{root-dir}}/tests/cargo-registry-contract-test"\n',
        "    @true\n",
        "Justfile disconnection",
    )
    ci_disconnected = replace_once(
        sources.workflow,
        "        run: just test-cargo-registry-contract\n",
        "        run: true\n",
        "CI disconnection",
    )
    # One mutant per superseded pin, so a repin can never quietly drop the
    # negative case for the revision it just replaced. `replace_once` already
    # refuses a fixture that is not unique; the guards below additionally refuse
    # a no-op fixture, which is what a forgotten `SQLX_CORE_REV` bump would
    # silently produce.
    require(
        SQLX_CORE_REV not in OLD_SQLX_CORE_REVS,
        "the accepted SQLx revision is also listed as a superseded one",
    )
    require(
        EXPECTED_GIT_HASHES["sqlx-core-0.8.0"] not in OLD_SQLX_CORE_HASHES,
        "the accepted SQLx Nix hash is also listed as a superseded one",
    )
    require(
        len(OLD_SQLX_CORE_REVS)
        == len(OLD_SQLX_CORE_SOURCES)
        == len(OLD_SQLX_CORE_HASHES),
        "every superseded SQLx revision needs its own source and Nix hash",
    )
    sqlx_mutants: list[tuple[SourceFiles, str]] = []
    for old_source, old_hash in zip(
        OLD_SQLX_CORE_SOURCES, OLD_SQLX_CORE_HASHES, strict=True
    ):
        sqlx_mutants.append(
            (
                SourceFiles(
                    **{
                        **sources.__dict__,
                        "packages": replace_once(
                            sources.packages,
                            f'"sqlx-core-0.8.0" = '
                            f'"{EXPECTED_GIT_HASHES["sqlx-core-0.8.0"]}";',
                            f'"sqlx-core-0.8.0" = "{old_hash}";',
                            f"superseded SQLx Nix hash {old_hash}",
                        ),
                    }
                ),
                "the exact seven workspace git output hashes changed",
            )
        )
        sqlx_mutants.append(
            (
                SourceFiles(
                    **{
                        **sources.__dict__,
                        "cargo_lock": replace_once(
                            sources.cargo_lock,
                            f'source = "{SQLX_CORE_SOURCE}"',
                            f'source = "{old_source}"',
                            f"superseded SQLx Cargo.lock revision {old_source}",
                        ),
                    }
                ),
                "Cargo.lock SQLx core must use the exact accepted Git revision",
            )
        )
    mutants = (
        (
            SourceFiles(**{**sources.__dict__, "lock_policy": old_registry}),
            "lock policy must not define alternate Cargo registries",
        ),
        (
            SourceFiles(**{**sources.__dict__, "packages": native_bypass}),
            "native builder count changed",
        ),
        (
            SourceFiles(**{**sources.__dict__, "packages": static_bypass}),
            "static builder count changed",
        ),
        (
            SourceFiles(**{**sources.__dict__, "packages": static_fetchurl_bypass}),
            "static Rust platform and its build-platform fetchurl",
        ),
        (
            SourceFiles(**{**sources.__dict__, "justfile": just_disconnected}),
            "Justfile must expose the executable Cargo registry contract",
        ),
        (
            SourceFiles(**{**sources.__dict__, "workflow": ci_disconnected}),
            "required lint CI must run the Cargo registry contract exactly once",
        ),
        *sqlx_mutants,
    )
    for index, (mutant, expected_error) in enumerate(mutants):
        try:
            validate_source_contract(mutant)
        except ContractError as error:
            require(
                expected_error in str(error),
                f"source mutant {index + 1} failed outside its intended oracle: {error}",
            )
            continue
        raise ContractError(f"source contract accepted hostile mutant {index + 1}")
    return len(mutants)


def resolve_locked_nixpkgs() -> dict[str, str]:
    """Resolve public nixpkgs through the root lock without flake evaluation."""

    lock = json.loads(read(FLAKE_LOCK))
    nodes = lock.get("nodes")
    root_name = lock.get("root")
    require(isinstance(nodes, dict), "flake.lock nodes must be an object")
    require(isinstance(root_name, str), "flake.lock root must name a node")

    node_name = root_name
    node = nodes.get(node_name)
    require(isinstance(node, dict), "flake.lock root node is missing")
    inputs = node.get("inputs")
    require(isinstance(inputs, dict), "flake.lock root inputs are missing")
    input_path = inputs.get("nixpkgs")
    if isinstance(input_path, str):
        node_name = input_path
    else:
        require(
            isinstance(input_path, list) and input_path,
            "root nixpkgs input must be a node or follows path",
        )
        for input_name in input_path:
            require(isinstance(input_name, str), "nixpkgs follows path is invalid")
            node = nodes.get(node_name)
            require(isinstance(node, dict), f"flake.lock node {node_name!r} is missing")
            node_inputs = node.get("inputs")
            require(
                isinstance(node_inputs, dict) and input_name in node_inputs,
                f"flake.lock input {node_name}.{input_name} is missing",
            )
            target = node_inputs[input_name]
            require(isinstance(target, str), "nixpkgs follows target must be one node")
            node_name = target

    nixpkgs_node = nodes.get(node_name)
    require(isinstance(nixpkgs_node, dict), "resolved nixpkgs node is missing")
    locked = nixpkgs_node.get("locked")
    require(isinstance(locked, dict), "resolved nixpkgs node is not locked")
    require(
        locked.get("type") == "github"
        and str(locked.get("owner", "")).lower() == "nixos"
        and locked.get("repo") == "nixpkgs",
        "root nixpkgs must resolve to public NixOS/nixpkgs",
    )
    required = ("type", "owner", "repo", "rev", "narHash")
    for key in required:
        require(
            isinstance(locked.get(key), str) and bool(locked[key]),
            f"resolved nixpkgs lock is missing {key}",
        )
    return {key: locked[key] for key in required}


def dependency_key(
    dependency: str, packages_by_name: dict[str, list[dict[str, Any]]]
) -> tuple[str, str]:
    """Resolve Cargo.lock's compact dependency reference unambiguously."""

    match = re.fullmatch(r"([^ ]+)(?: ([^ ]+)(?: \((.+)\))?)?", dependency)
    require(match is not None, f"invalid Cargo.lock dependency {dependency!r}")
    name, version, source = match.groups()
    choices = packages_by_name.get(name, [])
    if version is not None:
        choices = [package for package in choices if package["version"] == version]
    if source is not None:
        choices = [package for package in choices if package.get("source") == source]
    require(
        len(choices) == 1,
        f"minimal lock cannot resolve dependency {dependency!r} unambiguously",
    )
    return name, str(choices[0]["version"])


def minimal_lock_contents() -> tuple[str, int]:
    """Extract dockerfile-parser's complete closure from the workspace lock."""

    contents = read(WORKSPACE_LOCK)
    parsed = tomllib.loads(contents)
    packages = parsed.get("package")
    require(isinstance(packages, list), "workspace Cargo.lock packages are missing")
    packages_by_name: dict[str, list[dict[str, Any]]] = {}
    for package in packages:
        require(isinstance(package, dict), "Cargo.lock package must be a table")
        packages_by_name.setdefault(str(package["name"]), []).append(package)

    wanted: set[tuple[str, str]] = set()
    pending = [(CRATE_NAME, CRATE_VERSION)]
    while pending:
        key = pending.pop()
        if key in wanted:
            continue
        matches = [
            package
            for package in packages_by_name.get(key[0], [])
            if package["version"] == key[1]
        ]
        require(len(matches) == 1, f"workspace lock must contain exactly one {key}")
        package = matches[0]
        if key == (CRATE_NAME, CRATE_VERSION):
            require(
                package.get("checksum") == CRATE_CHECKSUM,
                "workspace lock changed dockerfile-parser's exact checksum",
            )
        wanted.add(key)
        for dependency in package.get("dependencies", []):
            require(isinstance(dependency, str), "Cargo.lock dependency must be text")
            pending.append(dependency_key(dependency, packages_by_name))

    chunks = re.split(r"(?=^\[\[package\]\]\n)", contents, flags=re.MULTILINE)
    require(len(chunks) == len(packages) + 1, "Cargo.lock package chunk count changed")
    selected_chunks: list[str] = []
    for package, chunk in zip(packages, chunks[1:], strict=True):
        key = (str(package["name"]), str(package["version"]))
        if key in wanted:
            selected_chunks.append(chunk.rstrip())
    require(
        len(selected_chunks) == len(wanted),
        "minimal Cargo.lock extraction lost a selected package",
    )
    root_package = "\n".join(
        (
            "[[package]]",
            'name = "cargo-registry-contract"',
            'version = "0.1.0"',
            "dependencies = [",
            f' "{CRATE_NAME}",',
            "]",
        )
    )
    header = chunks[0].rstrip()
    return "\n\n".join((header, root_package, *selected_chunks)) + "\n", len(wanted)


def write_minimal_project(directory: Path) -> tuple[Path, Path, int]:
    """Create a real binary that links and executes dockerfile-parser."""

    source = directory / "source"
    (source / "src").mkdir(parents=True)
    (source / "Cargo.toml").write_text(
        "\n".join(
            (
                "[package]",
                'name = "cargo-registry-contract"',
                'version = "0.1.0"',
                'edition = "2021"',
                "",
                "[dependencies]",
                f'{CRATE_NAME} = "={CRATE_VERSION}"',
                "",
            )
        ),
        encoding="utf-8",
    )
    (source / "src/main.rs").write_text(
        "use dockerfile_parser::Dockerfile;\n\n"
        "fn main() {\n"
        '    let parsed = Dockerfile::parse("FROM scratch").expect("parse fixture");\n'
        '    println!("{}", parsed.iter_stages().count());\n'
        "}\n",
        encoding="utf-8",
    )
    # Make every invocation prove a fresh compile while leaving package
    # semantics unchanged. Nix otherwise reuses the successful test output and
    # no longer exposes cargoBuildHook's --offline evidence in the new log.
    (source / ".contract-run-id").write_text(directory.name + "\n", encoding="utf-8")
    lock_contents, dependency_count = minimal_lock_contents()
    lock_file = source / "Cargo.lock"
    lock_file.write_text(lock_contents, encoding="utf-8")
    return source, lock_file, dependency_count


def nix_expression(
    helper_path: Path,
    locked_nixpkgs: dict[str, str],
    project_source: Path,
    lock_file: Path,
    *,
    static: bool = False,
) -> str:
    """Evaluate the exact repository helper around a real buildRustPackage."""

    locked_json = json.dumps(json.dumps(locked_nixpkgs))
    if static:
        platform_arguments = """
    inherit (pkgs) lib;
    inherit (pkgs.pkgsStatic) rustPlatform;
    inherit (pkgs.pkgsStatic.buildPackages) fetchurl;"""
        package_name = "cargo-registry-contract-static"
    else:
        platform_arguments = """
    inherit (pkgs) lib rustPlatform fetchurl;"""
        package_name = "cargo-registry-contract"
    return f"""
let
  source = builtins.fetchTree (builtins.fromJSON {locked_json});
  pkgs = import source {{ system = builtins.currentSystem; }};
  workspaceRustPlatform = import {json.dumps(str(helper_path))} {{{platform_arguments}
  }};
  contractPackage = workspaceRustPlatform.buildRustPackage {{
    pname = {json.dumps(package_name)};
    version = "0.1.0";
    src = builtins.path {{
      path = {json.dumps(str(project_source))};
      name = "cargo-registry-contract-source";
    }};
    cargoLock.lockFile = builtins.path {{
      path = {json.dumps(str(lock_file))};
      name = "cargo-registry-contract-Cargo.lock";
    }};
    doCheck = false;
  }};
in
{{
  package = contractPackage;
  cargoDeps = contractPackage.cargoDeps;
  passthrough = workspaceRustPlatform.workspaceFetchurl {{
    name = "cargo-registry-passthrough-probe";
    url = {json.dumps(PASSTHROUGH_URL)};
    sha256 = pkgs.lib.fakeSha256;
  }};
}}
"""


def fetchurl_probe_expression(helper_path: Path, locked_nixpkgs: dict[str, str]) -> str:
    """Expose URL, checksum, passthru, and platform args after the wrapper."""

    locked_json = json.dumps(json.dumps(locked_nixpkgs))
    platforms = json.dumps(PROBE_PLATFORMS)
    return f"""
let
  source = builtins.fetchTree (builtins.fromJSON {locked_json});
  pkgs = import source {{ system = builtins.currentSystem; }};
  workspaceRustPlatform = import {json.dumps(str(helper_path))} {{
    inherit (pkgs) lib rustPlatform fetchurl;
  }};
  singular = workspaceRustPlatform.workspaceFetchurl {{
    name = "cargo-registry-singular-probe";
    url = {json.dumps(API_URL)};
    sha256 = {json.dumps(PROBE_CHECKSUM)};
    meta.platforms = builtins.fromJSON {json.dumps(platforms)};
    passthru.contractMarker = "singular-retained";
  }};
  plural = workspaceRustPlatform.workspaceFetchurl {{
    name = "cargo-registry-plural-probe";
    urls = [ {json.dumps(API_URL)} {json.dumps(PASSTHROUGH_URL)} ];
    sha256 = {json.dumps(PROBE_CHECKSUM)};
    meta.platforms = builtins.fromJSON {json.dumps(platforms)};
    passthru.contractMarker = "plural-retained";
  }};
in
{{
  singular = {{
    inherit (singular) urls outputHash contractMarker;
    platforms = singular.meta.platforms;
  }};
  plural = {{
    inherit (plural) urls outputHash contractMarker;
    platforms = plural.meta.platforms;
  }};
}}
"""


def run(
    command: list[str], *, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    result = subprocess.run(
        command,
        cwd=ROOT,
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    print(f"$ {shlex.join(command)}", file=sys.stderr)
    if result.stdout:
        print(result.stdout, end="" if result.stdout.endswith("\n") else "\n")
    if result.stderr:
        print(
            result.stderr,
            end="" if result.stderr.endswith("\n") else "\n",
            file=sys.stderr,
        )
    return result


def evaluate_value(expression: str) -> Any:
    result = run(["nix", "eval", "--json", "--impure", "--expr", expression])
    require(result.returncode == 0, "Nix value evaluation failed:\n" + result.stderr)
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise ContractError(f"Nix returned invalid value JSON: {error}") from error


def validate_fetchurl_probe(helper_path: Path, locked_nixpkgs: dict[str, str]) -> None:
    """Prove singular/plural URL rewrites preserve every unrelated argument."""

    probe = evaluate_value(fetchurl_probe_expression(helper_path, locked_nixpkgs))
    require(isinstance(probe, dict), "fetchurl probe must return an attribute set")
    require(
        probe.get("singular")
        == {
            "urls": [STATIC_URL],
            "outputHash": PROBE_CHECKSUM,
            "platforms": PROBE_PLATFORMS,
            "contractMarker": "singular-retained",
        },
        "singular URL rewrite changed its checksum, passthru, platforms, or URL",
    )
    require(
        probe.get("plural")
        == {
            "urls": [STATIC_URL, PASSTHROUGH_URL],
            "outputHash": PROBE_CHECKSUM,
            "platforms": PROBE_PLATFORMS,
            "contractMarker": "plural-retained",
        },
        "plural URL rewrite changed its checksum, passthru, platforms, or URLs",
    )


def evaluate_derivations(expression: str) -> dict[str, dict[str, Any]]:
    result = run(
        [
            "nix",
            "derivation",
            "show",
            "--recursive",
            "--impure",
            "--expr",
            expression,
        ]
    )
    require(
        result.returncode == 0,
        "workspace Rust helper evaluation failed:\n" + result.stderr,
    )
    try:
        derivations = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise ContractError(f"Nix returned invalid derivation JSON: {error}") from error
    require(isinstance(derivations, dict), "Nix derivation output must be an object")
    return derivations


def normalize_store_path(path: object, store_directory: Path) -> str:
    """Accept both absolute and store-relative paths emitted by Nix.

    Nix 2.32's derivation JSON schema version 3 emits store basenames for
    derivation keys and output paths.  Earlier Nix releases emit absolute
    paths.  Normalize either representation without accepting nested relative
    paths or a path from a different store.
    """

    require(
        store_directory.is_absolute(),
        f"selected Nix store must be absolute: {store_directory}",
    )
    require(isinstance(path, str), "derivation JSON path must be text")
    parsed = Path(path)
    if parsed.is_absolute():
        require(
            parsed.parent == store_directory and str(parsed) == path,
            f"derivation JSON path escaped {store_directory}: {path!r}",
        )
        return str(parsed)
    require(
        path not in ("", ".", "..") and parsed.name == path,
        f"derivation JSON returned an invalid store basename: {path!r}",
    )
    return str(store_directory / path)


def normalize_derivation_paths(
    derivations: dict[Any, Any], store_directory: Path
) -> dict[str, dict[str, Any]]:
    """Index derivations by one canonical absolute store path."""

    normalized: dict[str, dict[str, Any]] = {}
    for path, derivation in derivations.items():
        require(isinstance(path, str), "derivation JSON key must be text")
        require(isinstance(derivation, dict), "derivation JSON value must be an object")
        canonical = normalize_store_path(path, store_directory)
        require(canonical not in normalized, f"duplicate derivation path {canonical}")
        normalized[canonical] = derivation
    return normalized


def require_derivation_schema_mutation_rejected() -> int:
    """Prove schema compatibility and reject unsafe path normalization."""

    store_directory = Path("/nix/store")
    selected = str(store_directory / "00000000000000000000000000000000-probe.drv")
    selected_output = str(store_directory / "11111111111111111111111111111111-probe")
    derivation = {"name": "probe"}
    version_two = {selected: derivation}
    version_three = {Path(selected).name: derivation}
    require(
        normalize_derivation_paths(version_two, store_directory)
        == normalize_derivation_paths(version_three, store_directory)
        == {selected: derivation},
        "absolute and store-relative derivation schemas must normalize identically",
    )
    require(
        normalize_store_path(selected_output, store_directory)
        == normalize_store_path(Path(selected_output).name, store_directory)
        == selected_output,
        "absolute and store-relative output paths must normalize identically",
    )

    invalid_paths: tuple[object, ...] = (
        "",
        ".",
        "..",
        "nested/probe.drv",
        "../probe.drv",
        "/foreign/store/00000000000000000000000000000000-probe.drv",
        "/nix/store/nested/00000000000000000000000000000000-probe.drv",
        None,
        1,
    )
    for invalid_path in invalid_paths:
        try:
            normalize_store_path(invalid_path, store_directory)
        except ContractError:
            continue
        raise ContractError(f"store path normalizer accepted {invalid_path!r}")

    try:
        normalize_store_path(Path(selected).name, Path("nix/store"))
    except ContractError as error:
        require(
            "selected Nix store must be absolute" in str(error),
            f"relative-store mutation failed outside its intended oracle: {error}",
        )
    else:
        raise ContractError("store path normalizer accepted a relative store")

    duplicate_schema = {selected: derivation, Path(selected).name: derivation}
    try:
        normalize_derivation_paths(duplicate_schema, store_directory)
    except ContractError as error:
        require(
            "duplicate derivation path" in str(error),
            f"duplicate-path mutation failed outside its intended oracle: {error}",
        )
    else:
        raise ContractError("derivation schema accepted duplicate canonical paths")

    try:
        normalize_derivation_paths({1: derivation}, store_directory)
    except ContractError as error:
        require(
            "derivation JSON key must be text" in str(error),
            f"non-text-key mutation failed outside its intended oracle: {error}",
        )
    else:
        raise ContractError("derivation schema accepted a non-text key")

    try:
        normalize_derivation_paths({selected: "not-an-object"}, store_directory)
    except ContractError as error:
        require(
            "derivation JSON value must be an object" in str(error),
            f"non-object mutation failed outside its intended oracle: {error}",
        )
    else:
        raise ContractError("derivation schema accepted a non-object value")

    absolute_output = {"outputs": {"out": {"path": selected_output}}}
    basename_output = {"outputs": {"out": {"path": Path(selected_output).name}}}
    require(
        output_path(absolute_output, store_directory)
        == output_path(basename_output, store_directory)
        == selected_output,
        "absolute and store-relative output schema must normalize identically",
    )
    for invalid_output in (None, "nested/probe"):
        try:
            output_path({"outputs": {"out": {"path": invalid_output}}}, store_directory)
        except ContractError:
            continue
        raise ContractError(
            f"derivation output schema accepted invalid path {invalid_output!r}"
        )

    # This is the exact implementation that passed under Nix 2.31 and failed
    # under Nix 2.32 in Actions: compare the absolute selected path directly
    # against a version-3 basename key.
    try:
        require(
            selected in version_three,
            "recursive derivations omitted a selected helper output",
        )
    except ContractError as error:
        require(
            "omitted a selected helper output" in str(error),
            f"absolute-key-only mutant failed outside its intended oracle: {error}",
        )
    else:
        raise ContractError(
            "derivation schema oracle accepted absolute-key-only mutant"
        )
    return 1


def one_derivation_named(
    derivations: dict[str, dict[str, Any]], name: str
) -> tuple[str, dict[str, Any]]:
    matches = [
        (path, derivation)
        for path, derivation in derivations.items()
        if isinstance(derivation, dict) and derivation.get("name") == name
    ]
    require(len(matches) == 1, f"expected exactly one {name!r} derivation")
    return matches[0]


def output_path(derivation: dict[str, Any], store_directory: Path) -> str:
    outputs = derivation.get("outputs")
    require(isinstance(outputs, dict), "derivation outputs are missing")
    output = outputs.get("out")
    require(isinstance(output, dict), "derivation out output is missing")
    path = output.get("path")
    require(isinstance(path, str) and path, "derivation output path is missing")
    return normalize_store_path(path, store_directory)


def expression_derivation_paths(expression: str) -> tuple[Path, dict[str, str]]:
    """Resolve selected derivations without platform-dependent name guesses."""

    paths = evaluate_value(
        f"""
let result = ({expression});
in {{
  storeDirectory = builtins.storeDir;
  package = result.package.drvPath;
  cargoDeps = result.cargoDeps.drvPath;
  passthrough = result.passthrough.drvPath;
}}
"""
    )
    require(isinstance(paths, dict), "derivation paths must be an attribute set")
    require(
        set(paths) == {"storeDirectory", "package", "cargoDeps", "passthrough"},
        "expression omitted a selected package, cargoDeps, or passthrough derivation",
    )
    store_path = paths.pop("storeDirectory")
    require(isinstance(store_path, str), "Nix store directory must be text")
    store_directory = Path(store_path)
    require(
        store_directory.is_absolute() and str(store_directory) == store_path,
        "Nix store directory must be one canonical absolute path",
    )
    require(
        all(
            isinstance(path, str)
            and path.endswith(".drv")
            and normalize_store_path(path, store_directory) == path
            for path in paths.values()
        ),
        "selected helper derivations must be direct children of the Nix store",
    )
    return store_directory, paths


def inspect_helper(expression: str) -> tuple[str, str, str, str]:
    """Validate FOD URL/checksum and non-crates passthrough semantically."""

    store_directory, selected = expression_derivation_paths(expression)
    derivations = normalize_derivation_paths(
        evaluate_derivations(expression), store_directory
    )
    require(
        all(path in derivations for path in selected.values()),
        "recursive derivations omitted a selected helper output",
    )
    package_drv = selected["package"]
    package = derivations[package_drv]
    cargo_deps = derivations[selected["cargoDeps"]]
    crate_drv, crate = one_derivation_named(
        derivations, f"crate-{CRATE_NAME}-{CRATE_VERSION}.tar.gz"
    )
    passthrough = derivations[selected["passthrough"]]

    structured = crate.get("structuredAttrs")
    require(isinstance(structured, dict), "crate FOD lacks structured attributes")
    require(
        structured.get("urls") == [STATIC_URL],
        f"crate FOD URL must be exactly {STATIC_URL}; got {structured.get('urls')!r}",
    )
    serialized = json.dumps(derivations, sort_keys=True)
    require(STATIC_URL in serialized, "derivations omitted the exact static URL")
    require(API_URL not in serialized, "derivations retained the crates.io API URL")

    outputs = crate.get("outputs")
    require(isinstance(outputs, dict), "crate FOD outputs are missing")
    crate_output = outputs.get("out")
    require(isinstance(crate_output, dict), "crate FOD output is missing")
    require(
        crate_output.get("hash") == CRATE_CHECKSUM
        and crate_output.get("hashAlgo") == "sha256"
        and crate_output.get("method") == "flat",
        "crate FOD must retain the exact flat Cargo.lock SHA-256",
    )

    passthrough_attrs = passthrough.get("structuredAttrs")
    require(
        isinstance(passthrough_attrs, dict)
        and passthrough_attrs.get("urls") == [PASSTHROUGH_URL],
        "workspace fetchurl must preserve a non-crates URL byte-for-byte",
    )
    return (
        package_drv,
        output_path(package, store_directory),
        output_path(cargo_deps, store_directory),
        crate_drv,
    )


def require_semantic_mutations_rejected(
    locked_nixpkgs: dict[str, str], project_source: Path, lock_file: Path
) -> int:
    """Reject API, broad-prefix, non-prefix, and checksum weakening mutants."""

    helper = read(RUST_PLATFORM)
    mutants = (
        (
            replace_once(
                helper,
                f'cratesIoStaticPrefix = "{STATIC_PREFIX}";',
                f'cratesIoStaticPrefix = "{API_PREFIX}";',
                "API restoration",
            ),
            "crate FOD URL must be exactly",
        ),
        (
            replace_once(
                helper,
                "if lib.hasPrefix cratesIoApiPrefix url then",
                "if true then",
                "overly broad rewrite",
            ),
            "workspace fetchurl must preserve a non-crates URL byte-for-byte",
        ),
        (
            replace_once(
                helper,
                f'cratesIoApiPrefix = "{API_PREFIX}";',
                'cratesIoApiPrefix = "https://crates.io/";',
                "non-prefix rewrite",
            ),
            "crate FOD URL must be exactly",
        ),
        (
            replace_once(
                helper,
                "      args\n      // lib.optionalAttrs (args ? url)",
                '      (args // { sha256 = "0000000000000000000000000000000000000000000000000000000000000000"; })\n'
                "      // lib.optionalAttrs (args ? url)",
                "checksum weakening",
            ),
            "crate FOD must retain the exact flat Cargo.lock SHA-256",
        ),
    )
    with tempfile.TemporaryDirectory(prefix="cargo-registry-helper-mutants-") as temp:
        for index, (mutant, expected_error) in enumerate(mutants):
            helper_path = Path(temp) / f"workspace-rust-platform-{index}.nix"
            helper_path.write_text(mutant, encoding="utf-8")
            expression = nix_expression(
                helper_path, locked_nixpkgs, project_source, lock_file
            )
            try:
                inspect_helper(expression)
            except ContractError as error:
                require(
                    expected_error in str(error),
                    f"helper mutant {index + 1} failed outside its intended oracle: {error}",
                )
                continue
            raise ContractError(f"semantic helper oracle accepted mutant {index + 1}")
    return len(mutants)


def credential_free_environment() -> dict[str, str]:
    """Expose no home, XDG path, token, secret, password, or SSH setting."""

    allowed = (
        "PATH",
        "LANG",
        "LC_ALL",
        "NIX_REMOTE",
        "NIX_SSL_CERT_FILE",
        "SSL_CERT_FILE",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
    )
    environment = {key: os.environ[key] for key in allowed if key in os.environ}
    require("HOME" not in environment, "credential-free build retained HOME")
    require(
        not any(key.startswith("XDG_") for key in environment),
        "credential-free build retained XDG paths",
    )
    require(
        not any(
            marker in key.upper()
            for key in environment
            for marker in ("TOKEN", "SECRET", "PASSWORD", "SSH", "GITHUB", "GITLAB")
        ),
        "credential-free build retained a credential variable",
    )
    return environment


def build_exact_fod(crate_drv: str) -> None:
    """Realize the archive before comparing a forced static-CDN rebuild.

    Nix's ``--rebuild`` compares against an *already built* store output. A
    fresh runner has no output to compare, so its first invocation must be an
    ordinary, non-substituted build of the same exact derivation. See
    https://releases.nixos.org/nix/nix-2.13.5/manual/command-ref/new-cli/nix3-build.html.
    """

    build_command = [
        "nix",
        "build",
        "--option",
        "substitute",
        "false",
        "--no-link",
        "--print-out-paths",
        "--print-build-logs",
        f"{crate_drv}^out",
    ]
    realized = run(build_command, env=credential_free_environment())
    require(realized.returncode == 0, "exact crate FOD realization failed:\n" + realized.stderr)
    realized_outputs = realized.stdout.splitlines()
    require(
        len(realized_outputs) == 1,
        f"crate FOD realization returned unexpected outputs: {realized_outputs!r}",
    )
    require(API_URL not in realized.stderr, "FOD realization contacted the crates.io API")
    realized_archive = Path(realized_outputs[0])
    require(realized_archive.is_file(), "realized crate FOD is not a regular file")
    require(
        hashlib.sha256(realized_archive.read_bytes()).hexdigest() == CRATE_CHECKSUM,
        "realized crate archive checksum changed",
    )

    rebuilt = run(
        build_command[:2] + ["--rebuild"] + build_command[2:],
        env=credential_free_environment(),
    )
    require(rebuilt.returncode == 0, "exact crate FOD rebuild failed:\n" + rebuilt.stderr)
    rebuilt_outputs = rebuilt.stdout.splitlines()
    require(
        rebuilt_outputs == realized_outputs,
        f"crate FOD rebuild returned unexpected output: {rebuilt_outputs!r}",
    )
    require(STATIC_URL in rebuilt.stderr, "FOD rebuild did not fetch the static URL")
    require(API_URL not in rebuilt.stderr, "FOD rebuild contacted the crates.io API")
    rebuilt_archive = Path(rebuilt_outputs[0])
    require(rebuilt_archive.is_file(), "rebuilt crate FOD is not a regular file")
    require(
        hashlib.sha256(rebuilt_archive.read_bytes()).hexdigest() == CRATE_CHECKSUM,
        "rebuilt crate archive checksum changed",
    )


def build_offline_package(
    package_drv: str, expected_output: str, cargo_deps: str
) -> None:
    """Compile, install, and execute the fixture through buildRustPackage."""

    result = run(
        [
            "nix",
            "build",
            "--no-link",
            "--print-out-paths",
            "--print-build-logs",
            f"{package_drv}^out",
        ],
        env=credential_free_environment(),
    )
    require(
        result.returncode == 0,
        "offline buildRustPackage compile/install failed:\n" + result.stderr,
    )
    require(
        result.stdout.splitlines() == [expected_output],
        "buildRustPackage returned an unexpected output path",
    )
    require(
        "Executing cargoBuildHook" in result.stderr
        and "cargoBuildHook flags:" in result.stderr
        and "--offline" in result.stderr
        and "Executing cargoInstallHook" in result.stderr,
        "real package build did not prove Cargo compilation in offline mode",
    )
    binary = Path(expected_output) / "bin/cargo-registry-contract"
    require(binary.is_file(), "buildRustPackage did not install the fixture binary")
    executed = run([str(binary)], env=credential_free_environment())
    require(
        executed.returncode == 0 and executed.stdout == "1\n",
        "installed fixture did not execute dockerfile-parser correctly",
    )

    config = Path(cargo_deps) / ".cargo/config.toml"
    require(config.is_file(), "built Cargo vendor directory omitted config.toml")
    cargo_config = read(config)
    require(
        cargo_config.count("[source.crates-io]") == 1,
        "generated Cargo config must define crates-io exactly once",
    )
    require(
        cargo_config.count('replace-with = "vendored-sources"') == 1,
        "generated Cargo config must have one crates-io replacement",
    )
    require(
        cargo_config.count("[source.") == 2
        and "registry =" not in cargo_config
        and REGISTRY_INDEX not in cargo_config,
        "generated Cargo config contains a duplicate/default-index source",
    )


def main() -> None:
    # Keep the cold/warm fake-Nix regression oracle inside the mandatory real
    # policy gate, so a fresh-runner repair cannot silently drop the rebuild.
    from cargo_registry_fod_contract import verify_fod_regressions

    verify_fod_regressions()
    sources = repository_sources()
    validate_source_contract(sources)
    source_mutants = require_source_mutations_rejected(sources)
    schema_mutants = require_derivation_schema_mutation_rejected()
    locked_nixpkgs = resolve_locked_nixpkgs()
    validate_fetchurl_probe(RUST_PLATFORM, locked_nixpkgs)
    with tempfile.TemporaryDirectory(prefix="cargo-registry-contract-") as temp:
        project_source, lock_file, dependency_count = write_minimal_project(Path(temp))
        expression = nix_expression(
            RUST_PLATFORM, locked_nixpkgs, project_source, lock_file
        )
        package_drv, package_output, cargo_deps, crate_drv = inspect_helper(expression)
        semantic_mutants = require_semantic_mutations_rejected(
            locked_nixpkgs, project_source, lock_file
        )
        static_expression = nix_expression(
            RUST_PLATFORM,
            locked_nixpkgs,
            project_source,
            lock_file,
            static=True,
        )
        inspect_helper(static_expression)
        build_exact_fod(crate_drv)
        build_offline_package(package_drv, package_output, cargo_deps)
    print(
        "validated 21 Cargo consumers, "
        f"{source_mutants + semantic_mutants + schema_mutants} hostile mutants, "
        f"{dependency_count} dependency crates, 2 platform importers, "
        "1 exact FOD, and 1 offline package"
    )


if __name__ == "__main__":
    main()
