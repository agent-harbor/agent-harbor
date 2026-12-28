#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for the workspace Rust archive-fetching policy."""

from __future__ import annotations

import hashlib
import base64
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
# oq's own Cargo.lock at the revision Cargo.lock pins for `org-query`, checked
# in so the Nix build needs no import-from-derivation (operator decision OQ1,
# 2026-11-23). cargoSetupHook refuses the build when it differs from the
# Cargo.lock of the fetched source, so a pin move cannot leave it behind.
OQ_LOCK = ROOT / "nix/oq-Cargo.lock"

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
    "vt100-0.16.2": "sha256-o4DcrnAk8XYQgdqB+Z5r8YvQax+EnFtwV36tzqwQ5sY=",
    "winfsp-sys-0.12.1+winfsp-2.1": "sha256-VOLbODev2ccxklcip7uWycs9Uaqr7D/tXl45ipUliH0=",
    # c56b25da90 (2026-10-24) vendored a patched `openssl-src` so the package
    # builds again. Reviewed into this inventory rather than exempted from it:
    # `Cargo.lock` pins it by exact revision on an agent-harbor-owned fork
    # (`?rev=9c8c9216...#9c8c9216...`), which is a stricter pin than the
    # branch-and-revision form the other git dependencies use, and its Nix
    # fixed-output hash is pinned here like every other.
    "openssl-src-300.6.1+3.6.3": "sha256-4rlVPEyeCtziEJbVMlpxSaKrCh2J90a4C8dT508Zs5Y=",
    # agent-harbor #679: tokio 1.52.3 plus three commits on the
    # `blocksense-network/tokio` fork (`agent-harbor-1.52.3`), pinned by exact
    # revision like openssl-src, through `[patch.crates-io]`.
    "tokio-1.52.3": "sha256-Jhr5NX4ZrTr0w+WZy5HlM8vQC9fmPtoS8YMnrz6Uj8M=",
    # `org-query`, the Org query library `ah` links (the oq repository),
    # pinned in Cargo.toml by exact revision (`?rev=e6c2c577...#e6c2c577...`)
    # and refused by nix/packages.nix in any other form. The `oq` and
    # `oq-musl` packages fetch that same revision with this hash as their
    # source (`oqSource`, operator decision OQ1 of 2026-11-23).
    "org-query-0.1.0": "sha256-L45E6qTCkkpa9xYeIinO32PYW9oawb5cGUA5RWRorC8=",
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
#             platform/crates/ah-admin-api/tests/pool_close_pg.rs reproduces against a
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
    oq_lock: str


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
        oq_lock=read(OQ_LOCK),
    )


def replace_once(source: str, old: str, new: str, mutation: str) -> str:
    require(source.count(old) == 1, f"{mutation} mutation fixture is not unique")
    return source.replace(old, new, 1)


def validate_source_contract(sources: SourceFiles) -> None:
    """Require the exact shared builder at all existing Rust consumers."""

    packages = sources.packages
    # `rec` is optional: it is a Nix idiom for an attrset whose attributes
    # reference each other, not part of the builder call, and requiring it
    # here put a hole in this very inventory -- see the note below.
    native_build = re.compile(
        r"workspaceRustPlatform\.buildRustPackage\s+(?:rec\s*)?\{"
    )
    static_build = re.compile(
        r"workspaceStaticRustPlatform\.buildRustPackage\s+(?:rec\s*)?\{"
    )
    build_starts = sorted(
        match.start()
        for pattern in (native_build, static_build)
        for match in pattern.finditer(packages)
    )
    # 17 native + 7 static. The 17th native builder is
    # `ah-command-trace-shim-binary`, added by 9824a26d15 (2026-10-21) for
    # transparent request capture; reviewed here, it takes
    # `workspaceRustPlatform.buildRustPackage` and `cargoLock =
    # workspaceCargoLock;` like every other consumer and bypasses neither, so
    # it is admitted to the inventory rather than exempted from it. These
    # counts exist so a NEW consumer cannot reach the registry without this
    # review, which is why they are updated by hand.
    #
    # The 6th and 7th static builders are `key-custody-musl`
    # (`ah-key-custody-musl-check`) and `server-socket-cleanup-musl`
    # (`ah-server-socket-cleanup-musl-check`). Reviewed on the same terms:
    # both take `workspaceStaticRustPlatform.buildRustPackage` and
    # `cargoLock = workspaceCargoLock;`, and neither `pkgs.rustPlatform` nor
    # `staticPkgs.rustPlatform` appears anywhere in the file, so both are
    # admitted rather than exempted.
    #
    # They are also why `rec` is now optional above. Both write
    # `buildRustPackage {` rather than `buildRustPackage rec {`, so the
    # builder-start patterns did not see them at all: `build_starts` still
    # counted 22 and passed, the native and static counts still matched, and
    # the only check that noticed was the `cargoLock` count at 24. A new
    # consumer could leave this hand-maintained inventory simply by omitting a
    # keyword it does not need -- which is the one thing these counts exist to
    # prevent. Matching the call with or without `rec` closes that, and the
    # inventory then agrees with the lock-policy count: 24 either way.
    #
    # The 8th static builder is `ah-mcp-connector-musl`, added by d019841cbf9
    # (2026-11-17) to ship the built-in SaaS connector server beside `ah` in
    # the packages for a stock Linux. Reviewed on the same terms: it takes
    # `workspaceStaticRustPlatform.buildRustPackage` and `cargoLock =
    # workspaceCargoLock;` and bypasses neither, so it is admitted rather
    # than exempted, which brings the inventory to 25.
    #
    # The 18th native and the 9th static builder are `oq` and `oq-musl`, the
    # Org query CLI every package ships beside `ah`. They vendored oq's own
    # Cargo.lock through `cargoHash`, outside this policy, until the operator
    # decided on 2026-11-19 to bring them under it with no exemption: each now
    # builds `--package org-query-cli --bin oq` from the workspace source and
    # `cargoLock = workspaceCargoLock;`, which crates/ah-bundled-oq made
    # possible by keeping the CLI package in Cargo.lock. That brings the
    # inventory to 27.
    #
    # The operator revisited that on 2026-11-23 (OQ1 (a)): the workspace
    # source changes on every commit, so every commit rebuilt `oq` in every
    # dev shell (issues/2026-11-21-the-release-macos-job-rebuilds-...). Both
    # builders now take oq's own repository at the revision Cargo.lock pins
    # for `org-query` (`src = oqSource;`) and oq's own lock through the SAME
    # lock policy and platform (`cargoLock = oqCargoLock;`, an import of
    # nix/workspace-cargo-lock.nix on nix/oq-Cargo.lock), so their crates.io
    # archives still come from the static CDN and the inventory stays at 27.
    # `cargoHash`, which vendored that lock around the policy before
    # 2026-11-19, stays refused.
    #
    # The 19th native builder is `agentharborfs-fuse-host-binary`, added by
    # b9cb75d28a7 (2026-11-21) to ship the FUSE host beside the daemon; that
    # commit did not update this inventory, so the contract failed on
    # `agents` from then on. Reviewed here on the usual terms: it takes
    # `workspaceRustPlatform.buildRustPackage` and `cargoLock =
    # workspaceCargoLock;` and bypasses neither, so it is admitted rather
    # than exempted, which brings the inventory to 28.
    #
    # Three more consumers landed without this inventory, and the contract
    # failed on `agents` from 2026-11-27 on. Each is reviewed here on the
    # usual terms; each takes the counted builder and `cargoLock =
    # workspaceCargoLock;` and bypasses neither, so each is admitted rather
    # than exempted:
    #
    # - the 20th native builder, `ah-mock-server`
    #   (`agent-harbor-mock-server`), added by 230c9f3cf89 (2026-11-27) to
    #   play scenario and fleet-scenario files;
    # - the 10th static builder, the `sandbox-crates-musl` check
    #   (`ah-sandbox-crates-musl-check`), added by 184a0e87d66 (2026-12-08)
    #   to compile the sandbox crates for the musl release target;
    # - the 11th static builder, `mock-agent-musl`, added by 210c2f64e4f
    #   (2026-12-09) for the CodeTracer test kit.
    #
    # That brings the inventory to 31.
    require(len(native_build.findall(packages)) == 20, "native builder count changed")
    require(len(static_build.findall(packages)) == 11, "static builder count changed")
    require(
        len(build_starts) == 31,
        "nix/packages.nix must retain exactly 31 workspace Rust packages",
    )
    require(
        "pkgs.rustPlatform.buildRustPackage" not in packages
        and "staticPkgs.rustPlatform.buildRustPackage" not in packages,
        "a Rust package bypasses the workspace builder",
    )
    # `cargoHash` vendors a package's OWN Cargo.lock through
    # fetchCargoVendor, around this policy's lock and its static-CDN
    # fetchurl. That is how `oq` sat outside the inventory until 2026-11-19
    # while still using a counted builder's platform, so it is refused
    # outright rather than only through the counts.
    require(
        "cargoHash" not in packages,
        "a Rust package vendors its own Cargo.lock through cargoHash",
    )
    require(
        packages.count("cargoLock = workspaceCargoLock;") == 29
        and packages.count("cargoLock = oqCargoLock;") == 2
        and packages.count("cargoLock =") == 31,
        "all 31 Rust packages must use only the shared Cargo.lock policy",
    )
    oq_builders = 0
    for index, start in enumerate(build_starts):
        end = (
            build_starts[index + 1] if index + 1 < len(build_starts) else len(packages)
        )
        block = packages[start:end]
        require(
            block.count("cargoLock = workspaceCargoLock;")
            + block.count("cargoLock = oqCargoLock;")
            == 1,
            f"workspace Rust package {index + 1} must use the lock policy once",
        )
        is_oq = re.match(
            r'[^\n]*\{\n\s*pname = "oq(?:-musl)?";\n', block
        ) is not None
        uses_oq_lock = "cargoLock = oqCargoLock;" in block
        require(
            is_oq == uses_oq_lock,
            f"workspace Rust package {index + 1}: only oq and oq-musl may use oq's own lock",
        )
        if is_oq:
            oq_builders += 1
            require(
                "src = oqSource;" in block,
                "oq must build from its pinned upstream revision (oqSource)",
            )
    require(oq_builders == 2, "oq and oq-musl must both be workspace Rust packages")

    require(
        packages.count("workspaceCargoLock = import ./workspace-cargo-lock.nix {") == 1
        and packages.count("oqCargoLock = import ./workspace-cargo-lock.nix {") == 1
        and packages.count("= import ./workspace-cargo-lock.nix {") == 2,
        "packages must import the workspace lock policy exactly once per lock",
    )
    require(
        packages.count("lockFile = ./oq-Cargo.lock;") == 1,
        "oq's lock policy must read the checked-in nix/oq-Cargo.lock",
    )
    # The source the oq builders compile is the fixed-output fetch of the
    # `org-query` pin, with the hash that `gitDeps` checks against Cargo.lock.
    require(
        packages.count('inherit (gitDeps."org-query-${oqLockEntry.version}") hash;') == 1
        and packages.count('rev = lockGitRevs."org-query-${oqLockEntry.version}";') == 1,
        "oqSource must fetch the org-query revision Cargo.lock pins, with its gitDeps hash",
    )
    # oq's lock goes through importCargoLock with no outputHashes, so it may
    # hold only checksummed crates.io packages besides oq's own members.
    oq_locked = tomllib.loads(sources.oq_lock).get("package")
    require(isinstance(oq_locked, list) and oq_locked, "nix/oq-Cargo.lock has no packages")
    for package in oq_locked:
        source = package.get("source")
        if source is None:
            continue
        require(
            source == f"registry+{REGISTRY_INDEX}" and "checksum" in package,
            f"nix/oq-Cargo.lock: {package.get('name')} is not a checksummed crates.io package",
        )
    require(
        any(package.get("name") == "org-query-cli" and "source" not in package for package in oq_locked),
        "nix/oq-Cargo.lock must be oq's own workspace lock (org-query-cli as a member)",
    )
    # `releaseCodegenUnits` (ab21c834d42, 2026-11-16) lowers the release
    # profile's codegen-units on aarch64 Linux only. It changes how crates are
    # compiled, not where their archives come from, so the injection admits it
    # beside the platform and fetchurl that this contract is about.
    native_platform = """workspaceRustPlatform = import ./workspace-rust-platform.nix {
        inherit lib;
        inherit (pkgs) rustPlatform fetchurl;
        inherit (pkgs.buildPackages) perl;
        inherit releaseCodegenUnits;
      };"""
    static_platform = """workspaceStaticRustPlatform = import ./workspace-rust-platform.nix {
        inherit lib;
        inherit (pkgs.pkgsStatic) rustPlatform;
        inherit (pkgs.pkgsStatic.buildPackages) fetchurl;
        inherit (pkgs.pkgsStatic.buildPackages) perl;
        inherit releaseCodegenUnits;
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
    # The hashes live in `gitDeps`, each one beside the revision it was
    # computed for, and `gitDepHashes` projects them out after checking those
    # revisions against Cargo.lock (nix/packages.nix). This parse requires the
    # annotated form: a bare name-to-hash map is exactly what let a Cargo.lock
    # bump leave a stale hash behind, which a fixed-output path already in a
    # cache then hid behind a green build on the wrong source.
    git_dep_block = re.search(
        r"gitDeps = \{(?P<body>.*?)\n      \};\n",
        packages,
        re.DOTALL,
    )
    require(git_dep_block is not None, "git dependency block is missing")
    parsed_deps = re.findall(
        r'"([^"]+)" = \{\s*rev = "([0-9a-f]{40})";\s*hash = "([^"]+)";\s*\};',
        git_dep_block.group("body"),
    )
    require(
        len(parsed_deps) == len(EXPECTED_GIT_HASHES),
        "every git dependency must declare a revision beside its output hash",
    )
    parsed_hashes = {name: output_hash for name, _rev, output_hash in parsed_deps}
    require(
        parsed_hashes == EXPECTED_GIT_HASHES,
        "the reviewed workspace git output hashes changed",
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
        helper.count("(args.nativeBuildInputs or [ ]) ++ [ perl ]") == 1,
        "workspace builder must put perl on every package's build PATH "
        "(openssl-src, vendored by ah-local-db's SQLCipher engine since SDS2)",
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
    # The form `oq` had before 2026-11-19: its own repository as the source
    # and its own Cargo.lock vendored through `cargoHash`.
    oq_own_lock = replace_once(
        sources.packages,
        '        pname = "oq";\n'
        "        inherit (oqLockEntry) version;\n"
        "        src = oqSource;\n"
        "        cargoLock = oqCargoLock;\n",
        '        pname = "oq";\n'
        "        inherit (oqLockEntry) version;\n"
        "        src = oqSource;\n"
        '        cargoHash = "sha256-JsXkoTBZZtbwLUQp/gBBprz7mG9NCO01dndXLn5XfQw=";\n',
        "oq own-lock vendoring",
    )
    # The form `oq` had from 2026-11-19 to OQ1 (2026-11-23): the workspace
    # source, which every commit changes, under the workspace lock.
    oq_workspace_source = replace_once(
        sources.packages,
        '        pname = "oq";\n'
        "        inherit (oqLockEntry) version;\n"
        "        src = oqSource;\n"
        "        cargoLock = oqCargoLock;\n",
        '        pname = "oq";\n'
        "        inherit (oqLockEntry) version;\n"
        "        src = rustWorkspaceSourceWithoutWebui;\n"
        "        cargoLock = oqCargoLock;\n",
        "oq workspace source",
    )
    # oq's lock taking a git dependency, which importCargoLock would fetch
    # with no reviewed hash.
    registry_source = f'source = "registry+{REGISTRY_INDEX}"'
    require(registry_source in sources.oq_lock, "oq lock git source mutation fixture is missing")
    oq_lock_git = sources.oq_lock.replace(
        registry_source, 'source = "git+https://example.invalid/fork?rev=0#0"', 1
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
                            f'hash = "{EXPECTED_GIT_HASHES["sqlx-core-0.8.0"]}";',
                            f'hash = "{old_hash}";',
                            f"superseded SQLx Nix hash {old_hash}",
                        ),
                    }
                ),
                "the reviewed workspace git output hashes changed",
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
            SourceFiles(**{**sources.__dict__, "packages": oq_own_lock}),
            "a Rust package vendors its own Cargo.lock through cargoHash",
        ),
        (
            SourceFiles(**{**sources.__dict__, "packages": oq_workspace_source}),
            "oq must build from its pinned upstream revision (oqSource)",
        ),
        (
            SourceFiles(**{**sources.__dict__, "oq_lock": oq_lock_git}),
            "is not a checksummed crates.io package",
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
    inherit (pkgs.pkgsStatic.buildPackages) fetchurl;
    inherit (pkgs.pkgsStatic.buildPackages) perl;"""
        package_name = "cargo-registry-contract-static"
    else:
        platform_arguments = """
    inherit (pkgs) lib rustPlatform fetchurl;
    inherit (pkgs.buildPackages) perl;"""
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
    inherit (pkgs.buildPackages) perl;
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
    return unwrap_derivation_envelope(derivations)


def unwrap_derivation_envelope(document: dict[Any, Any]) -> dict[Any, Any]:
    """Return the derivation map from any supported `nix derivation show` schema.

    Up to schema version 3 the document IS the map of derivation path to
    derivation. Version 4 (Nix 2.35, installed by setup-nix on the Ubuntu
    ephemeral runners) wraps it as ``{"derivations": {...}, "version": 4}``.
    Only that exact envelope is unwrapped. A document that merely contains a
    ``derivations`` key alongside anything else is treated as a map and then
    fails the per-derivation checks, rather than being silently reinterpreted.
    """

    if set(document) == {"derivations", "version"} and isinstance(
        document.get("derivations"), dict
    ):
        return document["derivations"]
    return document


def derivation_input_drvs(derivation: dict[str, Any]) -> object:
    """A derivation's input-derivation map across derivation JSON schemas.

    Schemas up to 3 carry it as ``inputDrvs``; version 4 moves it to
    ``inputs.drvs`` (beside ``inputs.srcs``). A derivation carrying both, or
    neither, is not a shape this contract understands, so it yields ``None``
    and the caller fails closed.
    """

    legacy = derivation.get("inputDrvs")
    inputs = derivation.get("inputs")
    modern = inputs.get("drvs") if isinstance(inputs, dict) else None
    if legacy is not None and modern is not None:
        return None
    return legacy if legacy is not None else modern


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
    version_four = {"derivations": version_three, "version": 4}
    require(
        normalize_derivation_paths(version_two, store_directory)
        == normalize_derivation_paths(version_three, store_directory)
        == normalize_derivation_paths(
            unwrap_derivation_envelope(version_four), store_directory
        )
        == {selected: derivation},
        "absolute, store-relative and enveloped derivation schemas must normalize identically",
    )
    # Only the exact v4 envelope is unwrapped; anything beside it stays a map
    # and must then fail the per-derivation shape check.
    for not_an_envelope in (
        {"derivations": version_three, "version": 4, "extra": {}},
        {"derivations": [], "version": 4},
    ):
        try:
            normalize_derivation_paths(
                unwrap_derivation_envelope(not_an_envelope), store_directory
            )
        except ContractError:
            continue
        raise ContractError(f"derivation envelope oracle accepted {not_an_envelope!r}")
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

    # The transport prewarm reads inputDrvs, so its schema handling gets the
    # same treatment: both representations must name the same installables,
    # and every malformed shape must fail closed rather than silently yield
    # an empty or spoofed pre-realization list.
    input_drv = str(store_directory / "22222222222222222222222222222222-curl.drv")
    input_basename = Path(input_drv).name
    require(
        input_derivation_selections(
            {"inputDrvs": {input_basename: {"outputs": ["dev", "out"],
                                            "dynamicOutputs": {}}}},
            store_directory,
        )
        == input_derivation_selections(
            {"inputDrvs": {input_drv: ["out", "dev"]}}, store_directory
        )
        == input_derivation_selections(
            {"inputs": {"drvs": {input_basename: {"outputs": ["dev", "out"],
                                                  "dynamicOutputs": {}}},
                        "srcs": []}},
            store_directory,
        )
        == [f"{input_drv}^dev", f"{input_drv}^out"],
        "absolute, store-relative and v4 inputs.drvs schemas must normalize identically",
    )

    invalid_inputs: tuple[dict[str, Any], ...] = (
        {},
        {"inputs": {}},
        {"inputs": {"drvs": {}}},
        {"inputs": {"drvs": None}},
        # Both schemas at once is ambiguous; neither wins.
        {
            "inputDrvs": {input_basename: ["out"]},
            "inputs": {"drvs": {input_basename: {"outputs": ["out"]}}},
        },
        {"inputDrvs": None},
        {"inputDrvs": []},
        {"inputDrvs": {}},
        {"inputDrvs": {input_basename: {"outputs": []}}},
        {"inputDrvs": {input_basename: {"outputs": None}}},
        {"inputDrvs": {input_basename: []}},
        {
            "inputDrvs": {
                input_basename: {"outputs": ["out"], "dynamicOutputs": {"a": {}}}
            }
        },
        {"inputDrvs": {input_basename: {"outputs": ["out"], "unexpected": 1}}},
        {"inputDrvs": {input_basename: {"outputs": ["out^evil"]}}},
        {"inputDrvs": {input_basename: {"outputs": ["out --option"]}}},
        {"inputDrvs": {input_basename: {"outputs": ["-out"]}}},
        {"inputDrvs": {input_basename: {"outputs": [None]}}},
        {"inputDrvs": {"nested/curl.drv": ["out"]}},
        {"inputDrvs": {"../curl.drv": ["out"]}},
        {
            "inputDrvs": {
                "/foreign/store/22222222222222222222222222222222-curl.drv": ["out"]
            }
        },
        {"inputDrvs": {input_basename.removesuffix(".drv"): ["out"]}},
        {"inputDrvs": {input_drv: ["out"], input_basename: ["out"]}},
    )
    input_mutants = 0
    for invalid_input in invalid_inputs:
        try:
            input_derivation_selections(invalid_input, store_directory)
        except ContractError:
            input_mutants += 1
            continue
        raise ContractError(f"inputDrvs schema oracle accepted {invalid_input!r}")

    return 1 + input_mutants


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


def input_derivation_selections(
    derivation: dict[str, Any], store_directory: Path
) -> list[str]:
    """Name a derivation's own input derivations as exact Nix installables.

    ``inputDrvs`` is the only place a derivation records which *other*
    derivations must be realized before it can run.  Nix 2.32's derivation
    JSON schema version 3 maps a store BASENAME to an object carrying
    ``outputs`` and ``dynamicOutputs``; earlier schemas map an ABSOLUTE
    ``.drv`` path to a bare list of output names.  Both representations are
    accepted and normalized to the same ``<absolute .drv>^<output>``
    installables, using the same strict path normalization as every other
    derivation path in this contract.

    Everything else fails closed.  A pre-realization that cannot name its
    inputs exactly must never quietly pre-realize *nothing* -- that would
    silently restore the cold-bootstrap failure this exists to avoid -- nor
    something other than what it claims.
    """

    inputs = derivation_input_drvs(derivation)
    require(isinstance(inputs, dict), "derivation inputDrvs are missing")
    selections: list[str] = []
    for path, record in inputs.items():
        drv = normalize_store_path(path, store_directory)
        require(
            drv.endswith(".drv"),
            f"inputDrvs entry is not a derivation: {path!r}",
        )
        if isinstance(record, dict):
            require(
                set(record) <= {"outputs", "dynamicOutputs"},
                f"inputDrvs entry {path!r} has unknown schema keys: {sorted(record)}",
            )
            # Dynamic derivations name outputs that do not exist until their
            # producer has run, so they cannot be pre-realized by name.
            require(
                not record.get("dynamicOutputs"),
                f"inputDrvs entry {path!r} uses unsupported dynamic outputs",
            )
            outputs = record.get("outputs")
        else:
            outputs = record
        require(
            isinstance(outputs, list) and bool(outputs),
            f"inputDrvs entry {path!r} has no output selection",
        )
        for output in outputs:
            # An output name may not smuggle a second installable, a flag, or
            # whitespace into the pre-realization argv.
            require(
                isinstance(output, str)
                and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]*", output) is not None,
                f"inputDrvs entry {path!r} has an invalid output name: {output!r}",
            )
            selections.append(f"{drv}^{output}")
    require(selections, "derivation declares no input derivations")
    require(
        len(set(selections)) == len(selections),
        "derivation declares duplicate input derivation selections",
    )
    return sorted(selections)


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


def inspect_helper(expression: str) -> tuple[str, str, str, str, list[str]]:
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
    # Derivation JSON up to schema 3 records the digest as hex plus
    # `hashAlgo`; schema 4 (Nix 2.33+) records it as one SRI string
    # (`sha256-<base64>`) and drops `hashAlgo`. Both must name the exact
    # Cargo.lock checksum.
    crate_sri = "sha256-" + base64.b64encode(bytes.fromhex(CRATE_CHECKSUM)).decode()
    legacy_hash = (
        crate_output.get("hash") == CRATE_CHECKSUM
        and crate_output.get("hashAlgo") == "sha256"
    )
    sri_hash = crate_output.get("hash") == crate_sri and "hashAlgo" not in crate_output
    require(
        (legacy_hash or sri_hash) and crate_output.get("method") == "flat",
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
        input_derivation_selections(crate, store_directory),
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


def build_exact_fod(crate_drv: str, input_selections: list[str]) -> None:
    """Realize the archive before comparing a forced static-CDN rebuild.

    Nix's ``--rebuild`` compares against an *already built* store output. A
    fresh runner has no output to compare, so its first invocation must be an
    ordinary, non-substituted build of the same exact derivation. See
    https://nix.dev/manual/nix/2.31/command-ref/new-cli/nix3-build.html.

    ``--option substitute false`` is a GLOBAL setting: it disables
    substitution for the whole input closure, not only for the derivation
    actually being asked for.  On a cold runner that turns this gate into a
    source build of the entire GNU bootstrap, which fails on an unrelated
    stale fixed-output tarball long before the crate archive is ever
    fetched.  The crate's own transport inputs are therefore pre-realized
    FIRST, with ordinary substitution and caching, in a stage that names
    only those inputs and deliberately never names the crate derivation.

    The crate's own realization below is unchanged and exactly as strict as
    before: non-substituted, credential-free, exact ``^out`` selection, and
    followed by the forced static-CDN ``--rebuild`` comparison.
    """

    require(
        bool(input_selections),
        "crate FOD transport prewarm has no input derivations to realize",
    )
    require(
        all(not selection.startswith(crate_drv) for selection in input_selections),
        "crate FOD transport prewarm must not name the target derivation",
    )
    prewarm_command = [
        "nix",
        "build",
        "--no-link",
        "--print-out-paths",
        "--print-build-logs",
        *input_selections,
    ]
    prewarmed = run(prewarm_command, env=credential_free_environment())
    require(
        prewarmed.returncode == 0,
        "crate FOD transport prewarm failed:\n" + prewarmed.stderr,
    )
    require(
        API_URL not in prewarmed.stderr,
        "FOD transport prewarm contacted the crates.io API",
    )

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
        (
            package_drv,
            package_output,
            cargo_deps,
            crate_drv,
            crate_inputs,
        ) = inspect_helper(expression)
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
        build_exact_fod(crate_drv, crate_inputs)
        build_offline_package(package_drv, package_output, cargo_deps)
    print(
        "validated 31 Cargo consumers, "
        f"{source_mutants + semantic_mutants + schema_mutants} hostile mutants, "
        f"{dependency_count} dependency crates, 2 platform importers, "
        "1 exact FOD, and 1 offline package"
    )


if __name__ == "__main__":
    main()
