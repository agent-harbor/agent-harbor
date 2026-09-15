#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Regenerate the lockfiles of this repository's FIRST-PARTY Cargo workspaces --
# the ones listed in `check-cargo-lock.py`'s DEFAULT_WORKSPACES -- in one
# operation. Today that is the root workspace and the `platform/` submodule.
#
# What it does NOT cover, and why
# -------------------------------
# Two other tracked `Cargo.lock` files exist. Both are deliberately outside the
# scope of this script because each is its own workspace root (confirm with
# `cargo locate-project --workspace --manifest-path <manifest>`) and therefore
# does not share the root `[workspace.package] version` that couples the locks
# below. A root version bump cannot invalidate them:
#
#     crates/cargo-test-catalog/tests/fixtures/golden-test-crate/Cargo.lock
#         A cargo-test-catalog fixture that declares an empty `[workspace]`
#         table on purpose ("Mark this as a standalone package, not part of the
#         parent workspace") and pins its own `version = "0.1.0"` rather than
#         inheriting the workspace one. It is test input, not shipped code.
#
#     vendor/agent-client-protocol-schema/Cargo.lock
#         Vendored third-party source. `vendor` is in the root workspace's
#         `exclude` list; the lock ships with the upstream crate and is not ours
#         to regenerate.
#
# Add a workspace to DEFAULT_WORKSPACES only if it is first-party AND its lock
# is coupled to the root version; this script then picks it up automatically.
#
# Why this exists
# ---------------
# This repository contains two first-party Cargo workspaces, not one:
#
#     Cargo.toml              the root workspace
#     platform/Cargo.toml     the commercial workspace, a git SUBMODULE
#
# `platform/` is invisible to the root workspace's `--workspace`: it resolves
# against its own `platform/Cargo.lock`. But its members depend on root crates
# by relative path (`ah-analytics = { path = "../../../crates/ah-analytics" }`),
# and a path dependency is locked WITH ITS VERSION. The root workspace's
# `[workspace.package] version` is therefore baked into the platform lock.
#
# So a root version bump invalidates BOTH locks, while `cargo update -w` at the
# root refreshes only one of them. That is exactly what happened at 0.4.0 ->
# 0.5.0 (commit e214be408): the root lock moved, `platform/Cargo.lock` kept
# pinning nine first-party crates at 0.4.0, and `scripts/hooks/check-cargo-lock.py`
# -- which checks both workspaces -- went red on every commit until the platform
# lock was repaired by hand. The gate catches the drift; this script prevents it.
#
# `scripts/bump-version.sh` calls this after rewriting the workspace version, so
# the normal `just bump-patch|bump-minor|bump-major|set-version` flow can no
# longer produce a half-updated pair. Run it directly (or `just
# refresh-cargo-locks`) after any hand edit that changes a version or a
# cross-workspace path dependency.
#
# Choice of cargo primitive
# -------------------------
# `cargo metadata --offline` (WITHOUT `--locked`), which is the narrowest
# lock-writing invocation cargo offers:
#
#   * It re-resolves and writes `Cargo.lock` as a side effect, but the resolver
#     preserves every existing lock entry it can. Only pins that the manifests
#     have actually invalidated move -- the nine first-party path deps, and
#     nothing else. `cargo generate-lockfile` would instead resolve from
#     scratch and re-pick third-party versions; plain `cargo update` would
#     deliberately move them to the newest compatible release.
#   * `--offline` forbids a registry-index refresh, so no third-party crate
#     CAN be bumped even in principle: cargo is unable to learn that a newer
#     version exists. This is a structural guarantee, not a convention.
#   * `cargo update --workspace` is not a substitute. `-w` means "the members
#     of THIS workspace", and the root crates are not members of the platform
#     workspace -- they are outside path dependencies, precisely the pins that
#     need to move.
#   * It builds nothing and downloads nothing, so it is seconds, not minutes.
#
# The same primitive already appears in `check-cargo-lock.py`'s `explain()`,
# which uses `cargo metadata` without `--locked` to compute what cargo would
# resolve. This script writes that answer instead of diffing it.
#
# `--offline` needs the pinned crates present in the local cargo cache. On a
# cold cache it fails loudly with a `cargo fetch` hint rather than silently
# reaching for the network; `--allow-network` is the deliberate escape hatch.

from __future__ import annotations

import argparse
import configparser
import importlib.util
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]

# The set of workspaces is owned by the gate, not duplicated here: whatever
# `check-cargo-lock.py` insists must satisfy `--locked` is exactly what this
# script must be able to regenerate. Adding a third workspace to the gate
# therefore extends the refresher automatically, and the two cannot drift.
_GATE_PATH = ROOT / "scripts" / "hooks" / "check-cargo-lock.py"
_SPEC = importlib.util.spec_from_file_location("check_cargo_lock", _GATE_PATH)
if _SPEC is None or _SPEC.loader is None:  # pragma: no cover - defensive
    raise RuntimeError(f"cannot load the Cargo lock gate from {_GATE_PATH}")
check_cargo_lock = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(check_cargo_lock)

WORKSPACES: tuple[str, ...] = check_cargo_lock.DEFAULT_WORKSPACES


def submodule_paths(root: Path = ROOT) -> set[str]:
    """Return the submodule paths declared in ``.gitmodules``.

    Used only to make the "not checked out" diagnostic actionable; a missing or
    unparsable `.gitmodules` degrades to a generic message rather than raising.
    """

    gitmodules = root / ".gitmodules"
    if not gitmodules.exists():
        return set()
    parser = configparser.ConfigParser()
    try:
        # `.gitmodules` is INI with tab-indented keys, which configparser
        # accepts. A hand-mangled file must not break a lock refresh.
        parser.read_string(gitmodules.read_text(encoding="utf-8"))
    except configparser.Error:
        return set()
    return {
        parser.get(section, "path").strip()
        for section in parser.sections()
        if parser.has_option(section, "path")
    }


def missing_manifest_message(relative: str, root: Path = ROOT) -> str:
    """Explain a manifest that is not on disk, naming the fix when we know it.

    Refusing here is the whole point of the recipe. A workspace that is absent
    because its submodule was never initialized is the one case where "skip it
    and report success" reproduces the original defect: the lock that nobody
    refreshed is the lock that nobody could see.
    """

    owning = next(
        (
            path
            for path in submodule_paths(root)
            if relative == path or relative.startswith(f"{path}/")
        ),
        None,
    )
    if owning is not None:
        return (
            f"ERROR: {relative} is missing because the `{owning}` submodule is not\n"
            f"       checked out, so its lockfile cannot be refreshed. Refusing to\n"
            f"       refresh only some of the workspaces -- that is exactly how the\n"
            f"       two locks drifted apart in the first place.\n"
            f"       Run: git submodule update --init {owning}"
        )
    return (
        f"ERROR: {relative} is missing, so its lockfile cannot be refreshed.\n"
        f"       Refusing to refresh only some of the workspaces."
    )


def refresh_command(manifest: Path, *, cargo: str, offline: bool) -> list[str]:
    """Build the lock-writing cargo invocation for ``manifest``.

    Deliberately NOT `--locked` (that would forbid the very rewrite we want)
    and deliberately NOT `generate-lockfile`/`update` (both re-pick versions
    this script must leave alone). See the module header.
    """

    command = [cargo, "metadata", "--format-version", "1"]
    if offline:
        command.append("--offline")
    command.extend(["--manifest-path", str(manifest)])
    return command


def refresh(manifest: Path, *, cargo: str = "cargo", offline: bool = True) -> bool:
    """Regenerate ``manifest``'s lockfile. Returns True when it changed.

    Raises ``subprocess.CalledProcessError`` when cargo refuses to resolve.
    """

    lock = manifest.parent / "Cargo.lock"
    before = lock.read_bytes() if lock.exists() else None
    result = subprocess.run(
        refresh_command(manifest, cargo=cargo, offline=offline),
        cwd=manifest.parent,
        capture_output=True,
        text=True,
        # Explicit UTF-8 for the same reason as the gate: cargo's JSON carries
        # non-cp1252 bytes and a Windows console would otherwise mis-decode it.
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if result.returncode != 0:
        raise subprocess.CalledProcessError(
            result.returncode,
            result.args,
            output=result.stdout,
            stderr=result.stderr,
        )
    after = lock.read_bytes() if lock.exists() else None
    return after != before


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Regenerate the lockfiles of this repository's first-party Cargo "
            "workspaces (root + platform/) together."
        )
    )
    parser.add_argument(
        "manifests",
        nargs="*",
        default=None,
        help="manifest paths to refresh (default: every workspace in DEFAULT_WORKSPACES)",
    )
    parser.add_argument("--cargo", default="cargo", help="cargo binary to invoke")
    parser.add_argument(
        "--allow-network",
        action="store_true",
        help=(
            "drop --offline. Only needed on a cold cargo cache; it permits a "
            "registry-index refresh, which can move third-party pins."
        ),
    )
    args = parser.parse_args(argv)

    explicit = [Path(m) for m in args.manifests] if args.manifests else None
    targets: list[tuple[str, Path]] = (
        [(str(m), m) for m in explicit]
        if explicit is not None
        else [(relative, ROOT / relative) for relative in WORKSPACES]
    )

    missing = [(relative, manifest) for relative, manifest in targets if not manifest.exists()]
    if missing:
        for relative, _ in missing:
            print(missing_manifest_message(relative), file=sys.stderr)
        return 1

    changed: list[str] = []
    for relative, manifest in targets:
        try:
            if refresh(manifest, cargo=args.cargo, offline=not args.allow_network):
                changed.append(relative)
        except subprocess.CalledProcessError as error:
            print(f"FAIL: could not refresh the lockfile for {relative}", file=sys.stderr)
            for line in (error.stderr or "").strip().splitlines():
                print(f"    {line}", file=sys.stderr)
            if not args.allow_network:
                print(
                    "    Offline resolution failed. If the local cargo cache is cold,\n"
                    "    run `cargo fetch` (or re-run with --allow-network, which may\n"
                    "    move third-party pins and must be reviewed in the diff).",
                    file=sys.stderr,
                )
            return 1
        print(f"ok: refreshed {relative} ({'updated' if relative in changed else 'no change'})")

    if changed:
        print(
            "\nLockfiles updated: "
            + ", ".join(f"{Path(relative).parent / 'Cargo.lock'}" for relative in changed)
            + "\nReview them with `git diff` and commit them TOGETHER with the change\n"
            "that invalidated them. `platform/Cargo.lock` lives in the submodule, so\n"
            "it needs its own commit plus a gitlink bump in the parent."
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
