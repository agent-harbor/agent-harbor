#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for the shared crates.io Cargo lock policy."""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import tempfile
from pathlib import Path
from typing import Any


ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ROOT / "nix/packages.nix"
POLICY = ROOT / "nix/workspace-cargo-lock.nix"
LOCK = ROOT / "flake.lock"
JUSTFILE = ROOT / "Justfile"
CI_WORKFLOW = ROOT / ".github/workflows/ci.yml"

CRATE_NAME = "dockerfile-parser"
CRATE_VERSION = "0.9.0"
CRATE_CHECKSUM = "aa53f9cb1532d7d7c19e269848ede84d7c80d59264c658469f0051a1d88c2780"
REGISTRY_INDEX = "https://github.com/rust-lang/crates.io-index"
STATIC_BASE = "https://static.crates.io/crates"
API_BASE = "https://crates.io/api/v1/crates"
STATIC_URL = f"{STATIC_BASE}/{CRATE_NAME}/{CRATE_VERSION}/download"
API_URL = f"{API_BASE}/{CRATE_NAME}/{CRATE_VERSION}/download"


class ContractError(RuntimeError):
    """The Cargo registry policy stopped satisfying its executable contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def validate_source_contract() -> None:
    """Require one shared policy and exactly the existing 21 consumers."""

    packages = read(PACKAGES)
    build_rust_package = re.compile(
        r"(?:pkgs|staticPkgs)\.rustPlatform\.buildRustPackage\s+rec\s*\{"
    )
    build_starts = [match.start() for match in build_rust_package.finditer(packages)]
    require(
        len(build_starts) == 21,
        "nix/packages.nix must have exactly 21 workspace buildRustPackage calls",
    )
    require(
        packages.count("cargoLock = workspaceCargoLock;") == 21,
        "nix/packages.nix must have exactly 21 workspaceCargoLock consumers",
    )
    require(
        packages.count("cargoLock =") == 21,
        "nix/packages.nix must not retain another Cargo lock policy",
    )
    for index, start in enumerate(build_starts):
        end = (
            build_starts[index + 1] if index + 1 < len(build_starts) else len(packages)
        )
        require(
            packages[start:end].count("cargoLock = workspaceCargoLock;") == 1,
            f"workspace buildRustPackage consumer {index + 1} must use the shared policy exactly once",
        )
    require(
        packages.count("workspaceCargoLock = import ./workspace-cargo-lock.nix {") == 1,
        "nix/packages.nix must define the shared Cargo lock policy exactly once",
    )
    require(
        packages.count("lockFile = ../Cargo.lock;") == 1
        and packages.count("outputHashes = gitDepHashes;") == 1,
        "shared policy import must preserve Cargo.lock and every git dependency hash",
    )
    duplicate_inline_lock = re.compile(
        r"cargoLock\s*=\s*\{\s*lockFile\s*=\s*\.\./Cargo\.lock;"
        r"\s*outputHashes\s*=\s*gitDepHashes;\s*\};",
        re.MULTILINE,
    )
    require(
        duplicate_inline_lock.search(packages) is None,
        "nix/packages.nix restored a duplicate inline Cargo lock policy",
    )

    policy = read(POLICY)
    require(
        policy.count(f'"{REGISTRY_INDEX}" = "{STATIC_BASE}";') == 1,
        "workspace policy must override crates.io with the static CDN exactly once",
    )
    require(
        policy.count("inherit lockFile outputHashes;") == 1,
        "workspace policy must preserve its lock file and git output hashes",
    )
    require(API_BASE not in policy, "workspace policy must not name the crates.io API")

    justfile = read(JUSTFILE)
    require(
        "test-cargo-registry-contract:" in justfile
        and 'tests/cargo-registry-contract-test"' in justfile,
        "Justfile must expose the focused Cargo registry contract",
    )
    workflow = read(CI_WORKFLOW)
    require(
        workflow.count("run: just test-cargo-registry-contract") == 1,
        "required lint CI must run the Cargo registry contract exactly once",
    )


def resolve_locked_nixpkgs() -> dict[str, str]:
    """Resolve the root nixpkgs input from flake.lock without evaluating the flake."""

    lock = json.loads(read(LOCK))
    nodes = lock.get("nodes")
    root_name = lock.get("root")
    require(isinstance(nodes, dict), "flake.lock nodes must be an object")
    require(isinstance(root_name, str), "flake.lock root must name a node")

    root = nodes.get(root_name)
    require(isinstance(root, dict), "flake.lock root node is missing")
    inputs = root.get("inputs")
    require(isinstance(inputs, dict), "flake.lock root inputs are missing")
    input_path = inputs.get("nixpkgs")

    if isinstance(input_path, str):
        node_name = input_path
    else:
        require(
            isinstance(input_path, list) and input_path,
            "flake.lock root nixpkgs input must be a node or follows path",
        )
        node_name = root_name
        for input_name in input_path:
            require(
                isinstance(input_name, str), "nixpkgs follows path must use strings"
            )
            node = nodes.get(node_name)
            require(isinstance(node, dict), f"flake.lock node {node_name!r} is missing")
            node_inputs = node.get("inputs")
            require(
                isinstance(node_inputs, dict) and input_name in node_inputs,
                f"flake.lock input {node_name}.{input_name} is missing",
            )
            target = node_inputs[input_name]
            require(
                isinstance(target, str),
                f"flake.lock input {node_name}.{input_name} must resolve to one node",
            )
            node_name = target

    nixpkgs_node = nodes.get(node_name)
    require(isinstance(nixpkgs_node, dict), "resolved nixpkgs node is missing")
    locked = nixpkgs_node.get("locked")
    require(isinstance(locked, dict), "resolved nixpkgs node is not locked")
    require(
        locked.get("type") == "github"
        and str(locked.get("owner", "")).lower() == "nixos"
        and locked.get("repo") == "nixpkgs",
        "root nixpkgs lock must resolve only to the public NixOS/nixpkgs repository",
    )

    required = ("type", "owner", "repo", "rev", "narHash")
    for key in required:
        require(
            isinstance(locked.get(key), str) and bool(locked[key]),
            f"resolved nixpkgs lock is missing {key}",
        )
    return {key: locked[key] for key in required}


def nix_expression(policy_path: Path, locked_nixpkgs: dict[str, str]) -> str:
    """Instantiate importCargoLock from a minimal checksum-pinned lock file."""

    minimal_lock = "\n".join(
        (
            "version = 4",
            "",
            "[[package]]",
            f'name = "{CRATE_NAME}"',
            f'version = "{CRATE_VERSION}"',
            f'source = "registry+{REGISTRY_INDEX}"',
            f'checksum = "{CRATE_CHECKSUM}"',
            "",
        )
    )
    return f"""
let
  source = builtins.fetchTree (builtins.fromJSON {json.dumps(json.dumps(locked_nixpkgs))});
  pkgs = import source {{ system = builtins.currentSystem; }};
  lockFile = builtins.toFile "Cargo.lock" {json.dumps(minimal_lock)};
  policy = import {json.dumps(str(policy_path))} {{ inherit lockFile; }};
in
pkgs.rustPlatform.importCargoLock policy
"""


def run(
    command: list[str], *, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        command,
        cwd=ROOT,
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def policy_derivations(
    policy_path: Path, locked_nixpkgs: dict[str, str]
) -> dict[str, dict[str, Any]]:
    expression = nix_expression(policy_path, locked_nixpkgs)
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
        "importCargoLock derivation evaluation failed:\n" + result.stderr,
    )
    try:
        derivations = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise ContractError(f"Nix returned invalid derivation JSON: {error}") from error
    require(isinstance(derivations, dict), "Nix derivation output must be an object")
    return derivations


def inspect_policy(
    policy_path: Path, locked_nixpkgs: dict[str, str]
) -> tuple[str, str]:
    """Use derivation semantics to find and validate the exact crate FOD."""

    derivations = policy_derivations(policy_path, locked_nixpkgs)
    crate_derivations: list[tuple[str, dict[str, Any]]] = [
        (drv_path, derivation)
        for drv_path, derivation in derivations.items()
        if isinstance(derivation, dict)
        and derivation.get("name") == f"crate-{CRATE_NAME}-{CRATE_VERSION}.tar.gz"
    ]
    require(
        len(crate_derivations) == 1,
        "recursive importCargoLock JSON must contain exactly one dockerfile-parser FOD",
    )
    drv_path, derivation = crate_derivations[0]
    structured = derivation.get("structuredAttrs")
    require(isinstance(structured, dict), "crate FOD must expose structured attributes")
    urls = structured.get("urls")
    require(
        urls == [STATIC_URL],
        f"crate FOD URL must be exactly {STATIC_URL}; got {urls!r}",
    )

    serialized = json.dumps(derivations, sort_keys=True)
    require(
        STATIC_URL in serialized, "recursive derivations omitted the static CDN URL"
    )
    require(
        API_URL not in serialized,
        "recursive derivations retained the crates.io API URL",
    )

    outputs = derivation.get("outputs")
    require(isinstance(outputs, dict), "crate FOD outputs are missing")
    output = outputs.get("out")
    require(isinstance(output, dict), "crate FOD out output is missing")
    require(
        output.get("hash") == CRATE_CHECKSUM
        and output.get("hashAlgo") == "sha256"
        and output.get("method") == "flat",
        "crate FOD must preserve the exact Cargo.lock checksum as a flat SHA-256",
    )
    output_path = output.get("path")
    require(
        isinstance(output_path, str) and output_path, "crate FOD output path is missing"
    )
    return drv_path, output_path


def require_mutations_rejected(locked_nixpkgs: dict[str, str]) -> int:
    """Prove the semantic oracle rejects changed and removed CDN overrides."""

    source = read(POLICY)
    exact_override = f'"{REGISTRY_INDEX}" = "{STATIC_BASE}";'
    require(source.count(exact_override) == 1, "policy mutation fixture is missing")
    mutants = (
        source.replace(exact_override, f'"{REGISTRY_INDEX}" = "{API_BASE}";', 1),
        source.replace(
            f"extraRegistries = {{\n    {exact_override}\n  }};",
            "extraRegistries = { };",
            1,
        ),
    )
    require(mutants[1] != source, "removed-override mutation fixture is missing")

    with tempfile.TemporaryDirectory(prefix="cargo-registry-mutants-") as temp_dir:
        for index, mutant in enumerate(mutants):
            mutant_path = Path(temp_dir) / f"workspace-cargo-lock-{index}.nix"
            mutant_path.write_text(mutant, encoding="utf-8")
            try:
                inspect_policy(mutant_path, locked_nixpkgs)
            except ContractError as error:
                require(
                    "crate FOD URL must be exactly" in str(error),
                    f"registry mutant {index} failed outside the semantic URL oracle: {error}",
                )
            else:
                raise ContractError(
                    f"semantic URL oracle accepted registry mutant {index}"
                )
    return len(mutants)


def credential_free_environment() -> dict[str, str]:
    """Expose only non-secret process settings to the exact FOD build."""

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
    require("HOME" not in environment, "credential-free build must not receive HOME")
    require(
        not any(key.startswith("XDG_") for key in environment),
        "credential-free build must not receive XDG paths",
    )
    require(
        not any(
            marker in key.upper()
            for key in environment
            for marker in ("TOKEN", "SECRET", "PASSWORD", "SSH", "GITHUB", "GITLAB")
        ),
        "credential-free build environment retained a credential variable",
    )
    return environment


def build_exact_fod(drv_path: str, expected_output: str) -> None:
    result = run(
        [
            "nix",
            "build",
            "--rebuild",
            "--option",
            "substitute",
            "false",
            "--no-link",
            "--print-out-paths",
            "--print-build-logs",
            f"{drv_path}^out",
        ],
        env=credential_free_environment(),
    )
    require(
        result.returncode == 0,
        "credential-free crate FOD build failed:\n" + result.stderr,
    )
    output_paths = result.stdout.splitlines()
    require(
        output_paths == [expected_output],
        f"credential-free build produced unexpected paths: {output_paths!r}",
    )
    require(
        STATIC_URL in result.stderr,
        "no-substitution FOD rebuild did not fetch the exact static CDN URL:\n"
        + result.stderr,
    )
    require(
        API_URL not in result.stderr,
        "no-substitution FOD rebuild contacted the crates.io API",
    )
    require(
        Path(expected_output).is_file(), "built crate FOD output is not a regular file"
    )
    digest = hashlib.sha256(Path(expected_output).read_bytes()).hexdigest()
    require(
        digest == CRATE_CHECKSUM,
        f"rebuilt crate FOD checksum changed: {digest}",
    )


def main() -> None:
    validate_source_contract()
    locked_nixpkgs = resolve_locked_nixpkgs()
    drv_path, output_path = inspect_policy(POLICY, locked_nixpkgs)
    mutant_count = require_mutations_rejected(locked_nixpkgs)
    build_exact_fod(drv_path, output_path)
    print(
        "validated 21 Cargo lock consumers, "
        f"{mutant_count} semantic registry mutants, and 1 credential-free crate FOD"
    )


if __name__ == "__main__":
    main()
