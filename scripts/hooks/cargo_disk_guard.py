#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Refuse to start a cargo build in a hook when the target filesystem is nearly full.

A pre-commit hook that builds `ah-cli` into a cold target directory writes
about 10 GiB. On a fleet manager's Mac that took the host from 11G to 1.2G
free, below Nix's `min-free`, which stalls every Nix operation on the machine
(issues/2026-11-08-the-milestone-hooks-build-ah-for-a-docs-only-commit-and-no-
hook-checks-free-disk-before-cargo.org). A build that starts below the floor
does not fail with a message about disk; it fails on a truncated object file,
or it succeeds and leaves the host unable to do anything else. So every hook
that starts cargo calls this first.
docs/contributors/Cargo-Target-Disk-Policy.md § 1 is the policy this applies:
free space on the volume, not the size of the directory, is the signal.

The floor is the free space the target directory's filesystem must hold:

* Linux (and anything else): 15 GiB.
* macOS: Nix's `min-free` (32 GiB, the level below which the Nix daemon starts
  collecting garbage and blocks) plus what the build itself writes, so a build
  never ends the host under `min-free`.

`AH_HOOK_MIN_FREE_DISK_GB` replaces the floor (whole GiB; `0` or `none` turns
the check off). The override does not create space; it only moves the line.

Usable as a library (`check`, `default_floor_gib`, `free_gib`) and as a script:
`cargo_disk_guard.py` checks `$CARGO_TARGET_DIR` (default `target`) and exits 0
to proceed or 78 (`EX_CONFIG`, as `scripts/run-test-suite.sh` does for the same
condition) with the reason on stderr.
"""

from __future__ import annotations

import os
import platform
import re
import shutil
import subprocess
import sys
from collections.abc import Mapping
from pathlib import Path

#: Environment variable that replaces the default floor, in whole GiB.
FLOOR_ENV = "AH_HOOK_MIN_FREE_DISK_GB"

#: Free space the Nix daemon keeps (`min-free` in the fleet's nix.conf); below
#: it Nix collects garbage before every build and stalls.
NIX_MIN_FREE_GIB = 32

#: What a cold `cargo build -p ah-cli` wrote on the Mac that prompted the
#: guard (11G -> 1.2G free). Added to Nix's floor on macOS so the build ends
#: above `min-free`, not at it.
BUILD_HEADROOM_GIB = 10

LINUX_FLOOR_GIB = 15

#: sysexits.h EX_CONFIG, the status `scripts/run-test-suite.sh` exits with.
EXIT_REFUSED = 78

_KIB_PER_GIB = 1024 * 1024

#: `<total> <used> <available> <capacity>` of a `df -P` record.
_DF_RECORD = re.compile(r"\s(\d+)\s+(\d+)\s+(\d+)\s+(?:\d+%|-)(?:\s|$)")


class GuardError(Exception):
    """The guard cannot decide, or decided to refuse; the message says why."""


def default_floor_gib(system: str | None = None) -> int:
    """The floor, in GiB, for `system` (`platform.system()` by default)."""
    if (system or platform.system()) == "Darwin":
        return NIX_MIN_FREE_GIB + BUILD_HEADROOM_GIB
    return LINUX_FLOOR_GIB


def configured_floor_gib(env: Mapping[str, str], system: str | None = None) -> int | None:
    """The floor in force, or None when the check is switched off.

    Raises GuardError for a value that is neither whole GiB nor `none`, so a
    typo cannot silently disable the check.
    """
    raw = env.get(FLOOR_ENV)
    if raw is None or raw.strip() == "":
        return default_floor_gib(system)
    value = raw.strip().lower()
    if value == "none":
        return None
    if not value.isdigit():
        raise GuardError(f"{FLOOR_ENV}={raw!r} is not a whole number of GiB (or 'none' to disable the check)")
    return None if int(value) == 0 else int(value)


def nearest_existing_ancestor(path: Path) -> Path:
    """`path`, or its closest ancestor that exists.

    The target directory is created lazily by cargo, and `df` on a missing path
    is an error rather than a lookup of its future filesystem. Symlinks are
    resolved first, so `..` and a link into another volume are followed as
    cargo's `mkdir -p` would. Every ancestor is on the same filesystem unless
    a mount point sits between them, which `mkdir -p` would then cross too.
    """
    probe = Path(os.path.realpath(path))
    while not probe.exists() and probe != probe.parent:
        probe = probe.parent
    return probe


def free_gib(path: Path) -> float | None:
    """Free space, in GiB, available to this user on the filesystem holding `path`.

    None when it cannot be determined. POSIX `df -P` prints one record per
    operand whose fourth field is the available space in 1024-byte blocks, the
    same on macOS and GNU coreutils
    (https://pubs.opengroup.org/onlinepubs/9699919799/utilities/df.html);
    Windows has no `df`, so it asks the OS.
    """
    probe = nearest_existing_ancestor(path)
    if platform.system() == "Windows":
        try:
            return shutil.disk_usage(probe).free / (_KIB_PER_GIB * 1024)
        except OSError:
            return None
    try:
        done = subprocess.run(["df", "-Pk", str(probe)], check=False, text=True, capture_output=True)
    except OSError:
        return None
    lines = done.stdout.splitlines()
    # Anchor on the three numeric columns and the capacity, not on the field
    # index: a filesystem or mount point whose name holds a space (macOS
    # `map auto_home`, an SMB share) shifts every index.
    record = _DF_RECORD.search(lines[1]) if done.returncode == 0 and len(lines) >= 2 else None
    return int(record.group(3)) / _KIB_PER_GIB if record else None


def check(target_dir: Path, env: Mapping[str, str] | None = None, system: str | None = None) -> str | None:
    """Return None when a cargo build may start, a warning when it could not be
    checked, and raise GuardError when the filesystem is below the floor."""
    env = os.environ if env is None else env
    floor = configured_floor_gib(env, system)
    if floor is None:
        return None
    free = free_gib(target_dir)
    if free is None:
        # Degrade to a warning rather than block every commit over an unreadable
        # `df`, the choice scripts/run-test-suite.sh makes for the same reason.
        return f"cargo disk guard: could not read the free space of {target_dir}; building without the {floor} GiB check"
    if free >= floor:
        return None
    raise GuardError(
        f"""refusing to start a cargo build: {int(free)} GiB free, at least {floor} GiB required
  target dir:  {target_dir}
  filesystem:  that of {nearest_existing_ancestor(target_dir)}
  floor:       {floor} GiB ({FLOOR_ENV}, default {default_floor_gib(system)} GiB for this platform; 0 turns the check off)

A build that starts here fails on a truncated object file, or finishes and
leaves the host below Nix's min-free ({NIX_MIN_FREE_GIB} GiB), which stalls every Nix
operation on it. Free space first (docs/contributors/Cargo-Target-Disk-Policy.md):

  just sweep-cargo-target --free-floor-gb={floor}

Lowering {FLOOR_ENV} does not create space; it only moves the line.
A commit that stages only docs (specs/, docs/, milestones/, issues/, *.md, *.org) builds nothing and is never refused."""
    )


def main(argv: list[str] | None = None, env: Mapping[str, str] | None = None) -> int:
    """Check `$CARGO_TARGET_DIR` (default `target`); 0 to proceed, 78 to refuse."""
    args = sys.argv[1:] if argv is None else argv
    env = os.environ if env is None else env
    if args:
        print(f"usage: {Path(sys.argv[0]).name} (takes no arguments)", file=sys.stderr)
        return 2
    target = Path(env.get("CARGO_TARGET_DIR") or "target")
    try:
        warning = check(target, env)
    except GuardError as error:
        print(f"cargo disk guard: {error}", file=sys.stderr)
        return EXIT_REFUSED
    if warning:
        print(warning, file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
