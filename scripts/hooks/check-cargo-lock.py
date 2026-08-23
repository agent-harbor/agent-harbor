#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Gate: every Cargo workspace in this repository must satisfy
# `cargo metadata --locked`.
#
# Why this exists
# ---------------
# `Cargo.lock` has been broken at HEAD five separate times in recent history,
# always the same way: a `"cc",` entry appears in the `detours-rs` package
# block. The pinned revision
# (blocksense-network/detours-rs @ d2551ceb4dc734f3f4fb36e3e6a0a533cdabd014)
# declares no build-dependencies at all, so that edge cannot be produced by
# resolution — it is carried forward by merges and rebases from the one commit
# that introduced it by hand. While it is present, `cargo metadata --locked`
# exits 101 and NOTHING in the workspace builds `--locked`.
#
# Nothing caught it, because nothing ran the check. That is what this is.
#
# Cargo's own diagnostic is:
#
#     error: the lock file <path> needs to be updated but --locked was passed
#     to prevent this
#
# which names neither the package nor the edge. That is why the same defect
# was misdiagnosed and re-introduced repeatedly. So on failure this hook
# re-resolves against a scratch copy of the lock and prints the exact diff
# cargo wanted to make, which turns a generic refusal into a specific one.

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


def check_locked(manifest: Path, cargo: str = "cargo") -> subprocess.CompletedProcess:
    """Run `cargo metadata --locked` against ``manifest``."""

    return _run(
        [
            cargo,
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--manifest-path",
            str(manifest),
        ],
        cwd=manifest.parent,
    )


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
            # `platform/` is a submodule; an un-initialised checkout is not a
            # lock-file defect and must not fail the commit.
            print(f"skipping {manifest} (not present)")
            continue
        result = check_locked(manifest, cargo=args.cargo)
        if result.returncode == 0:
            print(f"ok: cargo metadata --locked ({manifest})")
            continue
        failed = True
        print(f"FAIL: cargo metadata --locked ({manifest})", file=sys.stderr)
        for line in (result.stderr or "").strip().splitlines():
            print(f"    {line}", file=sys.stderr)
        print(explain(manifest, cargo=args.cargo), file=sys.stderr)

    if failed:
        print(
            "\nThe lock file does not satisfy --locked, so no --locked build in\n"
            "this workspace can succeed. See scripts/hooks/check-cargo-lock.py.",
            file=sys.stderr,
        )
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
