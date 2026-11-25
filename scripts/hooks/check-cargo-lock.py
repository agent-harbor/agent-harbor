#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Gate: every Cargo workspace in this repository must satisfy
# `cargo metadata --locked`.
#
# Why this exists
# ---------------
# The `detours-rs -> cc` edge in `Cargo.lock` has flip-flopped for months. It is
# spurious, and it must NOT be in the lock. The pinned d2551ceb manifest is the
# authority, and it declares exactly one dependency:
#
#     [dependencies.windows]
#     version = "0.48"
#
# There is no `[build-dependencies]` section at all. The crate does ship a
# `build.rs`, but it shells out to `nmake` to build Detours and then emits
# `cargo:rustc-link-*`; it never calls `cc::Build::new()`. So `cc` is not a
# dependency of this package by any route.
#
# An earlier revision of this header asserted the opposite -- that `cc` was a
# real build dependency and that cargo would "put it straight back" if removed.
# That was checked and is false. With the edge deleted, `cargo metadata` over
# the complete unfiltered graph re-resolves and *keeps* it deleted, and this
# hook then passes for the complete graph and for all nine production targets,
# including both `*-pc-windows-msvc` targets -- the ones the edge was supposed
# to be required for. The regression tests in `scripts/test_check_cargo_lock.py`
# derive the expected edge set from Cargo metadata rather than from assumptions,
# and they pass with the edge absent.
#
# So: if `cc` reappears under `detours-rs`, it was reintroduced by a merge, a
# stale lock, or a MODIFIED CARGO CHECKOUT -- not by cargo resolving the pinned
# revision. Remove it and re-run this hook.
#
# That third cause is worth naming because it is the convincing one. Cargo reads
# `CARGO_HOME/git/checkouts/detours-rs-*/<short-rev>/` as a working tree, so if
# anything edits a file there, `cargo metadata` faithfully reports a manifest
# that does not exist at the pinned revision and `--locked` then insists the lock
# match it. That happened on a Windows dev box: the checkout had gained a
# hand-added `[build-dependencies] cc = "1"`, which made every tool agree the
# edge was required and produced a very convincing wrong answer. Check the
# checkout before believing the tool:
#
#     git -C <checkout> status --porcelain          # must be empty
#     git -C <checkout> show <rev>:Cargo.toml       # object store, not worktree
#
# and restore it with `git -C <checkout> checkout -- .` if it is dirty.
#
# Historically nothing caught the drift because the relevant hosts did not run
# the same check. This gate makes the contract identical everywhere. Its
# regression tests compare the pinned package's manifest and resolved
# dependency node from Cargo metadata with the lock entry, rather than
# assigning dependencies based on assumptions about what a build script does.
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
import json
import re
import shutil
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


LOCK_PACKAGE = re.compile(
    r"\[\[package\]\]\n(?:(?!\[\[)(?:[^\n]*\n))*", re.MULTILINE
)


def extraneous_packages(manifest: Path, cargo: str = "cargo") -> list[str]:
    """Packages the lock pins that the resolve does not use at all.

    `cargo metadata --locked` answers the question "does this lock SATISFY the
    graph", and that is only half of lockfile validity. It never prunes, so a
    lock still carrying a package no manifest requires resolves at rc=0 and
    then breaks every command that resolves for a build. That is not a
    hypothetical: an extraneous `ah-proc-contain` subtree in
    `platform/Cargo.lock` left this hook green while `cargo clippy --locked`
    refused with rc=101 (agent-harbor-pm,
    2026-11-22-the-platform-cargo-lock-fails-locked-after-the-ah-proc-contain-addition.md).

    No build is needed to see the difference, which is why this is checked here
    rather than left to a command that compiles. It costs one more
    `cargo metadata`: 4 s for the root workspace and 1 s for `platform/`,
    measured 2026-11-22.

    `--all-features` is required and is NOT redundant with the calls above.
    `Cargo.lock` pins every package reachable through ANY feature, while
    `cargo metadata` resolves default features only, so comparing against the
    default resolve reports each optional dependency as extraneous. Measured on
    this repo: the default resolve made 20 of them look extraneous on a clean
    tree -- `dbus-secret-service`, `tss-esapi`, `sherpa-onnx`, `whisper-rs`,
    `picky-asn1` and friends -- which would have turned every commit red. With
    `--all-features` both workspaces come out exact: 1819 of 1819 and 709 of
    709.
    """

    lock = manifest.parent / "Cargo.lock"
    if not lock.exists():
        return []
    command = [
        cargo,
        "metadata",
        "--locked",
        "--all-features",
        "--format-version",
        "1",
        "--manifest-path",
        str(manifest),
    ]
    completed = _run(command, cwd=manifest.parent)
    if completed.returncode != 0:
        # The --locked checks above already report an unsatisfiable lock. Do
        # not turn one diagnostic into two that disagree about the cause.
        return []
    try:
        resolved = {
            (package["name"], package["version"])
            for package in json.loads(completed.stdout or "")["packages"]
        }
    except (ValueError, KeyError, TypeError):
        # Unparseable metadata is reported by the --locked check itself; do not
        # turn a diagnostic that already fired into a second, confusing one.
        return []
    locked: set[tuple[str, str]] = set()
    for block in LOCK_PACKAGE.findall(lock.read_text(encoding="utf-8")):
        name = re.search(r'^name = "(.+)"$', block, re.MULTILINE)
        version = re.search(r'^version = "(.+)"$', block, re.MULTILINE)
        if name and version:
            locked.add((name.group(1), version.group(1)))
    if not locked:
        # The lock parsed to nothing, so the comparison would report every
        # resolved package as missing rather than any package as extraneous.
        # Say nothing instead of saying something false.
        return []
    return [f"{name} {version}" for name, version in sorted(locked - resolved)]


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

    # Refuse before the first check when the cargo this gate drives is not on
    # PATH, instead of dying inside `subprocess.run` with a FileNotFoundError
    # traceback. The traceback is exit 1 with no `ok:` line, which is also what
    # a genuinely unsatisfiable lock in the FIRST workspace looks like from
    # outside -- so the two were indistinguishable to a caller that kept only
    # the exit code. On 2026-11-22 that cost three days: two runs of this gate
    # exited 1 because `nix develop` had been invoked from the WORKSPACE ROOT,
    # whose dev shell carries python3 but no Rust toolchain, and `cd`-ing into
    # this repo inside the shell does not change which shell is active. The
    # repo's pure-Python hooks passed in the same runs, so the environment
    # looked healthy and the lock looked guilty.
    cargo_path = (args.cargo if Path(args.cargo).is_absolute()
                  else shutil.which(args.cargo))
    if not cargo_path:
        print(
            f"FAIL: cannot verify any Cargo lock because '{args.cargo}' is not on\n"
            "    PATH. This gate drives cargo, so it must run inside this repo's\n"
            "    dev shell. Note that `nix develop` activates the flake of the\n"
            "    directory it is INVOKED from: run it with the cwd set to this\n"
            "    repository, not the workspace root, and cd elsewhere only inside\n"
            "    the shell.",
            file=sys.stderr,
        )
        return 1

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
            extra = extraneous_packages(manifest, cargo=args.cargo)
            if extra:
                failed = True
                print(
                    f"FAIL: {manifest.parent / 'Cargo.lock'} pins "
                    f"{len(extra)} package(s) the resolve does not use",
                    file=sys.stderr,
                )
                for entry in extra:
                    print(f"        {entry}", file=sys.stderr)
                print(
                    "    `cargo metadata --locked` accepts these because it never\n"
                    "    prunes, but any command that resolves for a build refuses\n"
                    f"    them. Remove them: cd {manifest.parent} && cargo update -w",
                    file=sys.stderr,
                )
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
