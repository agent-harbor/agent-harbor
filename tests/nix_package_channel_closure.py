#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""DBISO-M1: every channel-bearing binary of a Nix output has its channel.

Used by tests/nix-package-channel-test
(specs/Local-State-Channels.md § Build channels and § Rollout order). Given
the `.drv` of a Nix output, it reads the output's whole derivation closure
(`nix derivation show --recursive`) and finds each Cargo build of this
workspace in it (a derivation whose `src` is the workspace source that
nix/packages.nix assembles and that has `cargoDeps`). Which Cargo packages
each one builds comes from its `cargoBuildFlags` (`--package`/`-p`; none means
the workspace's default members).

A package is **channel-bearing** when it links `ah-domain-types`, which
compiles the build channel in. That is computed from `cargo metadata`
(normal and build dependencies, all features, every target platform), so
the classification follows the dependency graph instead of a hand-kept list,
and errs on the side of channel-bearing.

* `--expect release`: every Cargo build in the closure that builds a
  channel-bearing package sets `AH_BUILD_CHANNEL=release` and no
  `AH_BUILD_CHECKOUT_REVISION` (a release build has no checkout id). At
  least one does, so an output whose builds were all dropped from the
  closure cannot pass.
* `--expect dev`: no Cargo build in the closure sets `AH_BUILD_CHANNEL` to
  anything but `dev` (unset is `dev`), and at least one builds a
  channel-bearing package.

It works from `.drv` files alone, so it checks outputs of other systems
(the aarch64-darwin app) that this host cannot build. Prints one line per
Cargo build; exits 1 with the reasons on a violation.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import subprocess
import sys

CHANNEL_CRATE = "ah-domain-types"
# The workspace sources of nix/packages.nix (`rustWorkspaceSource`,
# `ahMigrateWorkspaceSource`); a store path's name follows its hash.
WORKSPACE_SOURCE_NAMES = ("ah-rust-workspace-src", "ah-migrate-workspace-src")


def channel_bearing_packages(metadata: dict) -> set[str]:
    """Names of the workspace packages that link CHANNEL_CRATE."""
    names = {pkg["id"]: pkg["name"] for pkg in metadata["packages"]}
    edges: dict[str, list[str]] = {}
    for node in metadata["resolve"]["nodes"]:
        edges[node["id"]] = [
            dep["pkg"]
            for dep in node["deps"]
            # `kind` is null for normal dependencies; dev-dependencies are
            # not linked into the shipped binaries.
            if any(kind["kind"] in (None, "build") for kind in dep["dep_kinds"])
        ]
    memo: dict[str, bool] = {}

    def links_channel(pkg_id: str, visiting: frozenset[str]) -> bool:
        if pkg_id in memo:
            return memo[pkg_id]
        if names[pkg_id] == CHANNEL_CRATE:
            result = True
        else:
            result = any(
                links_channel(dep, visiting | {pkg_id})
                for dep in edges.get(pkg_id, [])
                if dep not in visiting
            )
        memo[pkg_id] = result
        return result

    return {
        names[member]
        for member in metadata["workspace_members"]
        if links_channel(member, frozenset())
    }


def built_packages(build_flags: str, default_members: list[str]) -> list[str]:
    """The Cargo packages named by a derivation's `cargoBuildFlags`."""
    tokens = build_flags.split()
    packages = [
        tokens[index + 1]
        for index, token in enumerate(tokens[:-1])
        if token in ("--package", "-p")
    ]
    packages += [token.split("=", 1)[1] for token in tokens if token.startswith("--package=")]
    return packages or default_members


def workspace_cargo_builds(drv: str) -> dict[str, dict]:
    shown = json.loads(
        subprocess.run(
            ["nix", "derivation", "show", "--recursive", drv],
            check=True,
            capture_output=True,
            text=True,
        ).stdout
    )
    # Nix 2.33+ wraps the map in {"derivations": ..., "version": ...}.
    derivations = shown.get("derivations", shown)
    builds = {}
    for path, derivation in derivations.items():
        env = derivation.get("env", {})
        src = env.get("src", "")
        if "cargoDeps" in env and any(src.endswith("-" + name) for name in WORKSPACE_SOURCE_NAMES):
            builds[path] = env
    return builds


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--drv", required=True, help="the output's .drv store path")
    parser.add_argument("--label", required=True, help="the output, for messages")
    parser.add_argument("--expect", required=True, choices=("release", "dev"))
    parser.add_argument(
        "--cargo-metadata",
        required=True,
        type=Path,
        help="`cargo metadata --format-version 1 --all-features` of this workspace",
    )
    args = parser.parse_args()

    metadata = json.loads(args.cargo_metadata.read_text())
    bearing = channel_bearing_packages(metadata)
    if "ah-cli" not in bearing:
        print(f"{args.label}: cargo metadata says ah-cli does not link {CHANNEL_CRATE}; refusing a graph that cannot be right")
        return 1
    id_to_name = {pkg["id"]: pkg["name"] for pkg in metadata["packages"]}
    default_members = [id_to_name[member] for member in metadata.get("workspace_default_members", [])]

    builds = workspace_cargo_builds(args.drv)
    errors: list[str] = []
    checked_bearing = 0
    for path, env in sorted(builds.items()):
        packages = built_packages(env.get("cargoBuildFlags", ""), default_members)
        channel = env.get("AH_BUILD_CHANNEL", "")
        has_revision = "AH_BUILD_CHECKOUT_REVISION" in env
        carrying = sorted(set(packages) & bearing)
        name = env.get("name", path)
        print(
            f"{args.label}: {name}: packages {','.join(packages)}; "
            f"channel-bearing {','.join(carrying) or '-'}; "
            f"AH_BUILD_CHANNEL={channel or '(unset: dev)'}"
            f"{'; checkout revision set' if has_revision else ''}"
        )
        if carrying:
            checked_bearing += 1
        if args.expect == "release":
            if carrying and (channel != "release" or has_revision):
                errors.append(
                    f"{name} builds the channel-bearing {','.join(carrying)} "
                    f"with AH_BUILD_CHANNEL={channel or '(unset: dev)'}"
                    f"{' and a checkout revision' if has_revision else ''}; "
                    "a release output must build it with AH_BUILD_CHANNEL=release and no checkout revision"
                )
        elif channel not in ("", "dev"):
            errors.append(f"{name} sets AH_BUILD_CHANNEL={channel} in a dev output")
    if checked_bearing == 0:
        errors.append(f"no Cargo build of a channel-bearing package found in the closure of {args.drv}")
    for error in errors:
        print(f"{args.label}: FAIL: {error}")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
