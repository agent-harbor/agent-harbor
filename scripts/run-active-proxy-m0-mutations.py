#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Run a complete Active Proxy Rust mutation scope with retained output.

Scopes (``--scope``):

* ``m0`` (default, ``just test-active-proxy-m0-mutations``): the M0
  architecture contract, cost harness, fixture, and report CLI in
  ``crates/ah-active-proxy-bench``.
* ``m2`` (``just test-active-proxy-m2-mutations``): the M2 provider-neutral
  logical items, SSE framer, per-provider decoders, limits, and release gate
  in ``crates/ah-active-proxy``.

Every ``*.rs`` file below the scope's source root is in scope. A missed or
timed-out mutant is a hard failure (cargo-mutants exits nonzero). By default
mutants run serially ``--in-place``, which is required while reviewing an
uncommitted milestone; ``--jobs N`` (N > 1) instead runs N mutants at a time,
each in its own cargo-mutants copy of the tree with its own target directory.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]


class Scope:
    """One milestone's mutation scope."""

    def __init__(self, name: str, package: str, timeout: int) -> None:
        self.name = name
        self.package = package
        self.source_root = REPO_ROOT / "crates" / package / "src"
        self.output_parent = REPO_ROOT / "target" / "active-proxy-mutations" / name
        self.timeout = timeout


SCOPES = {
    # Whole-package test-phase deadline. The single-threaded package run
    # takes about 38 s on native Windows under the Repro dev environment
    # and 70-77 s as the cargo-mutants baseline, so the former 30 s
    # deadline timed out the UNMUTATED baseline and no mutant was tested.
    # On a loaded host the same package took 137-233 s (2026-09-30, CPU
    # 40-100% busy with unrelated work), because its fixture tests are
    # bound by process creation. 120 s would time out that baseline too,
    # so the deadline is about 2x the worst observed run.
    "m0": Scope("m0", "ah-active-proxy-bench", 480),
    # The single-threaded ah-active-proxy package (unit tests plus the
    # fragmentation, limit, and adversarial suites) takes about 36 s on
    # native Windows (2026-10-01); 300 s leaves the same headroom for a
    # loaded host or several concurrent mutant jobs.
    "m2": Scope("m2", "ah-active-proxy", 300),
}


def cargo_command() -> str:
    """Use the pinned Cargo directly on Windows, bypassing command shims.

    The Cargo that ships beside the active ``rustc`` wins: the Repro dev
    environment provisions its own toolchain on PATH while ``CARGO_HOME`` can
    still name a rustup proxy for a different release. Pairing that Cargo
    with the environment's ``rustc`` mixes toolchains in one target
    directory; with rlibs from the other release present, the unmutated
    baseline fails with E0514 (crate compiled by an incompatible rustc).
    """
    rustc = shutil.which("rustc")
    if os.name == "nt" and rustc:
        sibling = Path(rustc).with_name("cargo.exe")
        if sibling.is_file():
            return str(sibling)
    cargo_home = os.environ.get("CARGO_HOME")
    if os.name == "nt" and cargo_home:
        candidate = Path(cargo_home) / "bin" / "cargo.exe"
        if candidate.is_file():
            return str(candidate)
    return "cargo"


def digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def source_digests(scope: Scope) -> dict[Path, str]:
    sources = sorted(scope.source_root.rglob("*.rs"))
    if not sources:
        raise RuntimeError(f"no Rust sources found below {scope.source_root}")
    return {path: digest(path) for path in sources}


def unique_log(scope: Scope) -> Path:
    directory = REPO_ROOT / "target" / "test-logs" / "active-proxy-mutations"
    directory.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())
    return directory / f"{scope.name}-{stamp}-{os.getpid()}-{time.time_ns()}.log"


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--scope", choices=sorted(SCOPES), default="m0")
    parser.add_argument(
        "--jobs",
        type=int,
        default=1,
        help="mutants run concurrently; above 1 each runs in its own copy of the tree",
    )
    args = parser.parse_args()
    if args.jobs < 1:
        parser.error("--jobs must be at least 1")
    return args


def main() -> int:
    args = parse_args()
    scope = SCOPES[args.scope]
    log_path = unique_log(scope)
    scope.output_parent.mkdir(parents=True, exist_ok=True)
    before = source_digests(scope)
    cargo = cargo_command()
    if args.jobs == 1:
        placement = ["--in-place"]
        env = None
    else:
        # Each copy must build into its own target directory; an inherited
        # CARGO_TARGET_DIR would make concurrent mutants share (and race on)
        # one build tree.
        placement = ["--jobs", str(args.jobs)]
        env = {
            key: value
            for key, value in os.environ.items()
            if key not in ("CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")
        }
    command = [
        cargo,
        "mutants",
        "--no-config",
        *placement,
        "--output",
        str(scope.output_parent),
        "--package",
        scope.package,
        "--test-tool",
        "nextest",
        # A timed-out mutant is still a hard failure: cargo-mutants exits
        # nonzero and that status is returned below.
        "--timeout",
        str(scope.timeout),
        "--build-timeout",
        "120",
        "--minimum-test-timeout",
        "15",
        "--all-logs",
        "--caught",
        "--colors",
        "never",
        "--annotations",
        "none",
    ]
    for path in before:
        command.extend(["--file", path.relative_to(REPO_ROOT).as_posix()])
    # The repository nextest profiles set fail-fast = false. Without an
    # explicit --fail-fast a mutant that an early test already kills keeps
    # running the rest of the serial package and can reach the deadline, which
    # cargo-mutants then reports as a TIMEOUT instead of a kill.
    command.extend(["--", "--profile", "single", "--fail-fast"])

    status = 1
    restoration_error = ""
    with log_path.open("x", encoding="utf-8", newline="\n") as log:
        version = subprocess.run(
            [cargo, "mutants", "--version"],
            cwd=REPO_ROOT,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            check=False,
        )
        log.write(f"tool={version.stdout.strip()}\n")
        log.write(f"scope={scope.name} package={scope.package} jobs={args.jobs}\n")
        log.write("command=" + subprocess.list2cmdline(command) + "\n")
        for path, sha256 in before.items():
            log.write(f"source_before={path.relative_to(REPO_ROOT)} sha256={sha256}\n")
        log.flush()

        if version.returncode != 0:
            log.write(f"FAILURE: cargo-mutants version probe exited {version.returncode}\n")
        else:
            try:
                completed = subprocess.run(
                    command,
                    cwd=REPO_ROOT,
                    env=env,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    check=False,
                )
                status = completed.returncode
            finally:
                after = source_digests(scope)
                changed = [
                    str(path.relative_to(REPO_ROOT))
                    for path, sha256 in before.items()
                    if after.get(path) != sha256
                ]
                added = [
                    str(path.relative_to(REPO_ROOT)) for path in after.keys() - before.keys()
                ]
                if changed or added:
                    restoration_error = (
                        "cargo-mutants did not restore the source tree: "
                        f"changed={changed}, added={sorted(added)}"
                    )
                    log.write(f"FAILURE: {restoration_error}\n")
                    status = 1

    size = log_path.stat().st_size
    if status == 0 and not restoration_error:
        print(
            f"Active Proxy {scope.name.upper()} mutation gate passed: {log_path} ({size} bytes)"
        )
        return 0
    print(
        f"Active Proxy {scope.name.upper()} mutation gate failed; "
        f"full output: {log_path} ({size} bytes)",
        file=sys.stderr,
    )
    return status or 1


if __name__ == "__main__":
    raise SystemExit(main())
