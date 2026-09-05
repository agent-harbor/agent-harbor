#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Gate: every Cargo workspace in this repository must satisfy
# `cargo metadata --locked`.
#
# Why this exists
# ---------------
# `Cargo.lock` repeatedly flip-flopped on the `detours-rs -> cc` edge, and this
# gate was originally written on the belief that the edge was spurious -- that
# the pinned d2551ceb manifest declared only `windows 0.48`. That belief was
# wrong, and it is why the entry oscillated instead of settling:
#
#   * the pinned manifest DOES declare `cc = "1"` under `[build-dependencies]`,
#     and its `build.rs` calls `cc::Build::new()`;
#   * Cargo.lock flattens build-dependencies into the same `dependencies` array
#     as normal ones, so the edge is REQUIRED for the lock to match the manifest;
#   * `cargo metadata --locked` accepts the lock WITH the edge, on every target
#     checked below -- including the Windows ones.
#
# So each time the edge was hand-removed to satisfy the old expectation, the lock
# no longer matched the manifest and the next cargo invocation wrote it straight
# back. Do not delete it again. This gate makes the contract identical
# everywhere; the companion assertion lives in
# `crates/cargo-test-catalog/tests/cargo_lock_contract.rs`.
#
# Cargo's own diagnostic is:
#
#     error: the lock file <path> needs to be updated but --locked was passed
#     to prevent this
#
# which names neither the package nor the edge. That is why the same defect was
# repeatedly misdiagnosed as host-specific. This hook checks the authoritative
# unfiltered graph, then proves the same lock is accepted when metadata is
# filtered for each production target. On failure it re-resolves against a
# scratch copy of the lock and prints the exact diff cargo wanted to make,
# which turns a generic refusal into a specific one.

from __future__ import annotations

import argparse
import difflib
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]

# Workspaces that carry their own lock file. `platform/` is a submodule with an
# independent workspace; a check that only covered the root would let it rot.
DEFAULT_WORKSPACES = ("Cargo.toml", "platform/Cargo.toml")

# Cargo.lock is global, so the complete-graph check is the lock-integrity gate.
# The filtered calls are compatibility probes: they refute the historical claim
# that the lock differs by host/target and exercise Cargo's target-filtered
# metadata path without requiring that target's standard library or linker.
# Keep this list aligned with the production Rust targets in nix/packages.nix,
# the macOS release, and the native Windows environment.
PORTABILITY_TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)


def _run(args: list[str], cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        args,
        cwd=cwd,
        capture_output=True,
        text=True,
        # Explicit UTF-8: `cargo metadata`'s JSON contains non-cp1252 bytes
        # (crate descriptions), and Python would otherwise decode a Windows
        # console with the ANSI code page and raise UnicodeDecodeError while
        # the underlying command actually succeeded.
        encoding="utf-8",
        errors="replace",
        check=False,
    )


def check_locked(
    manifest: Path,
    cargo: str = "cargo",
    filter_platform: str | None = None,
) -> subprocess.CompletedProcess:
    """Run `cargo metadata --locked` against ``manifest``.

    ``filter_platform`` exercises another target's dependency graph without
    requiring that target's compiler, standard library, linker, or operating
    system. Leaving it unset checks Cargo's complete, target-independent lock.
    """

    command = [
        cargo,
        "metadata",
        "--locked",
        "--format-version",
        "1",
        "--manifest-path",
        str(manifest),
    ]
    if filter_platform is not None:
        command.extend(["--filter-platform", filter_platform])
    return _run(command, cwd=manifest.parent)


def check_portable(
    manifest: Path,
    cargo: str = "cargo",
    targets: tuple[str, ...] = PORTABILITY_TARGETS,
) -> list[tuple[str | None, subprocess.CompletedProcess]]:
    """Check the complete lock and every requested target metadata filter."""

    complete = check_locked(manifest, cargo=cargo)
    if complete.returncode != 0:
        # A global lock mismatch necessarily invalidates every filtered call.
        # Avoid printing the same Cargo diagnostic once per target.
        return [(None, complete)]
    return [(None, complete)] + [
        (target, check_locked(manifest, cargo=cargo, filter_platform=target))
        for target in targets
    ]


def explain(manifest: Path, cargo: str = "cargo") -> str:
    """Return the lock diff cargo would have written, as a diagnostic.

    The lock file is restored byte-for-byte before returning, so running this
    never leaves the working tree changed. If the lock is already dirty, we
    say so and skip the re-resolution rather than risk clobbering local work.
    """

    lock = manifest.parent / "Cargo.lock"
    if not lock.exists():
        return f"    {lock} does not exist."

    dirty = _run(["git", "status", "--porcelain", "--", str(lock)], cwd=manifest.parent)
    if dirty.stdout.strip():
        return (
            f"    {lock} has uncommitted changes, so the exact drift was not\n"
            f"    computed. Run `cargo metadata --manifest-path {manifest}` and\n"
            f"    inspect `git diff -- {lock}`."
        )

    before = lock.read_bytes()
    try:
        _run(
            [cargo, "metadata", "--format-version", "1", "--manifest-path", str(manifest)],
            cwd=manifest.parent,
        )
        after = lock.read_bytes()
    finally:
        lock.write_bytes(before)

    if after == before:
        return (
            "    Re-resolving did not change the lock, so the drift is not a\n"
            "    dependency edge. Run the cargo command above for the full error."
        )

    diff = difflib.unified_diff(
        before.decode("utf-8", "replace").splitlines(),
        after.decode("utf-8", "replace").splitlines(),
        fromfile=f"a/{lock.name} (committed)",
        tofile=f"b/{lock.name} (what cargo resolves)",
        lineterm="",
        n=3,
    )
    body = "\n".join(f"    {line}" for line in diff)
    return (
        "    Cargo resolves a different lock. Apply exactly this, then re-run:\n"
        f"{body}"
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "manifests",
        nargs="*",
        default=None,
        help="manifest paths to check (default: every workspace in the repo)",
    )
    parser.add_argument("--cargo", default="cargo", help="cargo binary to invoke")
    args = parser.parse_args(argv)

    manifests = [Path(m) for m in args.manifests] if args.manifests else [
        ROOT / relative for relative in DEFAULT_WORKSPACES
    ]

    failed = False
    for manifest in manifests:
        if not manifest.exists():
            failed = True
            print(
                f"FAIL: cannot verify Cargo lock because {manifest} is not present",
                file=sys.stderr,
            )
            continue
        checks = check_portable(manifest, cargo=args.cargo)
        failures = [(target, result) for target, result in checks if result.returncode != 0]
        for target, result in checks:
            label = target or "complete graph"
            stream = sys.stderr if result.returncode != 0 else sys.stdout
            status = "FAIL" if result.returncode != 0 else "ok"
            print(
                f"{status}: cargo metadata --locked ({manifest}; {label})",
                file=stream,
            )
        if not failures:
            continue

        failed = True
        for target, result in failures:
            label = target or "complete graph"
            print(f"    [{label}]", file=sys.stderr)
            for line in (result.stderr or "").strip().splitlines():
                print(f"        {line}", file=sys.stderr)
        print(explain(manifest, cargo=args.cargo), file=sys.stderr)

    if failed:
        print(
            "\nCargo lock verification failed. Every configured workspace must be\n"
            "present and satisfy --locked. See scripts/hooks/check-cargo-lock.py.",
            file=sys.stderr,
        )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
