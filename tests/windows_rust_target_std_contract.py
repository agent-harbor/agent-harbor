#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Every Windows release job's Rust target has its standard library declared.

THIS TEST IS EXPECTED TO FAIL until reprobuild publishes a native
windows-aarch64 engine, whose `aarch64-pc-windows-msvc` rustc archive carries
the arm64 Windows release job's standard library (reprobuild-pm
milestones/2026-11-24-Aarch64-Release-Legs.milestones.org, WA-M9). Its one
known failure is `build-windows-arm64`; any other failure is a new defect. It is deliberately not wired into CI. See
issues/2026-11-22-the-windows-arm64-release-job-has-no-aarch64-rust-standard-library.org.

Release dry run 44977765846 (agents @ d5682cdb09ca), job "Build Windows
installers (arm64)", reached `just build-cli-windows-arm64` after 8.5 hours
and failed on the first crate:

    error[E0463]: can't find crate for `std`
      = note: the `aarch64-pc-windows-msvc` target may not be installed

The recipe runs `cargo build --target aarch64-pc-windows-msvc` inside the
Reprobuild dev environment. That environment's `rustc` is the stdlib
catalog's `rustc` package (`repro.nim`, `uses: "rustc >=1.94"`), realized
from rust-lang's `rust-<ver>-<host triple>.tar.xz`, which carries the
standard library of its HOST triple and of no other. Which archive is
realized is decided by the CPU the `repro` engine was built for
(`hostRealizationTarget`), not by the runner: the job installs the
`windows-x86_64` reprobuild release (the only Windows row of
`.github/release-platforms.json`), Windows on Arm runs it under x64
emulation, and it selects the x86_64 archive. So the arm64 job compiles with
an x86_64 rustc whose sysroot has only `x86_64-pc-windows-msvc`.
(issues/2026-11-22-the-windows-arm64-release-job-has-no-aarch64-rust-standard-library.org)

This contract checks that statically, from the files that decide it:

* `.github/workflows/release.yml`: each job whose `runs-on` names a Windows
  runner, its runner architecture, and the `just` recipes it runs;
* `Justfile`: those recipes' dependency closure, and every
  `--target <arch>-pc-windows-<abi>` they pass;
* the sibling `reprobuild` checkout: the Windows `tarball` arms of
  `libs/repro_dsl_stdlib/src/repro_dsl_stdlib/packages/rustc.nim` (which
  archive, for which CPU), and the Windows rows of
  `.github/release-platforms.json` (which engine CPUs exist).

A target is declared for a job only when the `rustc` archive the job's
engine selects carries it. That is the route reprobuild is taking: a native
windows-aarch64 engine selects the aarch64 rustc arm, and the x64 engine
under emulation is rejected for that leg (Distribution-And-Packaging.md
§7.1 W1(c), W8). A `rust-std` catalog row does not count: no dev environment
can realize one. A route that merges another target's library into a dev
environment's rustc was decided (RB1, 2026-11-23) and then closed as
superseded by the native route (2026-11-25); the generic need is reprobuild-pm
issue 2026-11-23-cargo-package-has-no-windows-cross-target.md, with no
owner. If reprobuild ever gains such a route, this check must learn to read
that declaration.

Limits of a static check, stated so nobody reads more into a pass: the
reprobuild checkout is the sibling's working tree, not the release the job
pins (`repro-version`), so a row or arm that exists there but not in the
pinned release passes here and still fails on the runner. Only the next
arm64 release job proves the toolchain.

The check then re-runs on altered copies of its inputs, so it cannot pass
vacuously: removing the x86_64 arm must fail the x64 job, an aarch64 arm
without a native engine must still fail the arm64 job, and an aarch64 arm
with one must pass it. No mocks: it parses the real files.
"""

from __future__ import annotations

import copy
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import sys

import yaml

ROOT = Path(__file__).resolve().parents[1]
RELEASE_WORKFLOW = ROOT / ".github/workflows/release.yml"
JUSTFILE = ROOT / "Justfile"
RUSTC_PACKAGE = Path("libs/repro_dsl_stdlib/src/repro_dsl_stdlib/packages/rustc.nim")
RELEASE_PLATFORMS = Path(".github/release-platforms.json")

# A Windows Rust target triple, as a recipe passes it to cargo or a script.
TARGET_FLAG = re.compile(r"--target[= ]([A-Za-z0-9_]+-pc-windows-[A-Za-z0-9_]+)")
# rust-lang's standalone toolchain archive: `rust-<version>-<host triple>.tar.<ext>`
# (https://forge.rust-lang.org/infra/other-installation-methods.html#standalone-installers).
TOOLCHAIN_ARCHIVE = re.compile(r"/rust-(\d+\.\d+\.\d+)-([A-Za-z0-9_-]+?)\.tar\.(?:xz|gz)$")


@dataclass(frozen=True)
class RustcArm:
    """One `tarball` arm of the catalog's `rustc` package."""

    version: str
    host_triple: str  # the one standard library the archive carries
    cpu: str
    os: str


def reprobuild_root() -> Path:
    """The reprobuild checkout the dev environment compiles its stdlib from.

    `REPROBUILD_SOURCE_ROOT` is what the Windows release jobs export; the
    workspace layout puts the checkout beside this repository.
    """
    explicit = os.environ.get("REPROBUILD_SOURCE_ROOT")
    return Path(explicit) if explicit else ROOT.parent / "reprobuild"


def rustc_arms(source: str) -> list[RustcArm]:
    """The `tarball` arms of `packages/rustc.nim`, from its source text.

    Each arm is a `tarball url = "..."` statement followed by indented
    `key = value` lines; the next `tarball` (or the end) closes it.
    """
    arms: list[RustcArm] = []
    for block in re.split(r"^\s*tarball\s+", source, flags=re.MULTILINE)[1:]:
        url = re.match(r'url\s*=\s*"([^"]+)"', block)
        cpu = re.search(r'^\s*cpu\s*=\s*"([^"]+)"', block, re.MULTILINE)
        os_ = re.search(r'^\s*os\s*=\s*"([^"]+)"', block, re.MULTILINE)
        if not (url and cpu and os_):
            continue
        archive = TOOLCHAIN_ARCHIVE.search(url.group(1))
        if not archive:
            continue
        arms.append(RustcArm(archive.group(1), archive.group(2), cpu.group(1), os_.group(1)))
    return arms


def windows_engine_cpus(platforms: dict) -> set[str]:
    """The CPUs reprobuild publishes a Windows engine for."""
    return {row.get("arch") for row in platforms.get("platforms", []) if row.get("platform") == "windows"}


def runner_cpu(runs_on: str) -> str:
    """The runner architecture a Windows job's `runs-on` selects.

    Both branches of the runner-mode switch name the same architecture
    (`windows-11-arm` / `eph-win-arm64`, `windows-latest` / `x64`).
    """
    return "aarch64" if re.search(r"arm", runs_on, re.IGNORECASE) else "x86_64"


def engine_cpu(runner: str, published: set[str]) -> str:
    """The CPU the job's `repro` engine selects tool arms for.

    A native engine when one is published for the runner; otherwise the x64
    one, which Windows on Arm runs under emulation and which reports x86_64.
    """
    return runner if runner in published else "x86_64"


def justfile_recipe(text: str, name: str) -> tuple[set[str], str]:
    """A recipe's dependencies (header) and body.

    A dependency with arguments is written `(dep arg)`; only its name
    matters here. Header words before the colon are parameters.
    """
    match = re.search(
        rf"^@?{re.escape(name)}(?: [^:\n]*)?:(?!=)([^\n]*)\n((?:[ \t]+.*\n|\n)*)", text, re.MULTILINE
    )
    if not match:
        raise LookupError(f"Justfile has no recipe {name}")
    deps = set(re.findall(r"[A-Za-z_][\w-]*", match.group(1).split("#", 1)[0]))
    return deps, match.group(2)


def recipe_targets(justfile: str, roots: set[str]) -> set[str]:
    """Every Windows target triple the recipes in `roots` and their dependencies pass."""
    seen: set[str] = set()
    pending = list(roots)
    targets: set[str] = set()
    while pending:
        name = pending.pop()
        if name in seen:
            continue
        seen.add(name)
        deps, body = justfile_recipe(justfile, name)
        targets.update(TARGET_FLAG.findall(body))
        pending.extend(deps - seen)
    return targets


def windows_jobs(workflow: dict) -> dict[str, tuple[str, set[str]]]:
    """job id -> (runner CPU, recipes it runs) for every Windows job that runs `just`."""
    jobs: dict[str, tuple[str, set[str]]] = {}
    for job_id, job in (workflow.get("jobs") or {}).items():
        runs_on = str(job.get("runs-on", ""))
        if not re.search(r"win", runs_on, re.IGNORECASE):
            continue
        recipes: set[str] = set()
        for step in job.get("steps") or []:
            recipes.update(re.findall(r"\bjust\s+([A-Za-z_][\w-]*)", str(step.get("run", ""))))
        if recipes:
            jobs[job_id] = (runner_cpu(runs_on), recipes)
    return jobs


def violations(workflow: dict, justfile: str, arms: list[RustcArm], platforms: dict) -> list[str]:
    found: list[str] = []
    published = windows_engine_cpus(platforms)
    jobs = windows_jobs(workflow)
    if not jobs:
        return ["release.yml has no Windows job that runs a `just` recipe"]
    for job_id, (runner, recipes) in sorted(jobs.items()):
        cpu = engine_cpu(runner, published)
        provided = {arm.host_triple for arm in arms if arm.os == "windows" and arm.cpu == cpu}
        for target in sorted(recipe_targets(justfile, recipes) - provided):
            found.append(
                f"{job_id}: builds --target {target}, but the dev environment's rustc there is the "
                f"{cpu} Windows arm (engine CPU {cpu} on a {runner} runner; published Windows engines: "
                f"{sorted(published)}), whose archive carries only {sorted(provided) or 'nothing'}"
            )
    return found


def self_checks(workflow: dict, justfile: str, arms: list[RustcArm], platforms: dict) -> list[str]:
    """Altered inputs whose verdict is known, so the check cannot pass vacuously."""
    failures: list[str] = []
    jobs = windows_jobs(workflow)
    for expected_job in ("build-windows-x64", "build-windows-arm64"):
        if expected_job not in jobs:
            failures.append(f"release.yml lost {expected_job}, which this check exists for")
    if "aarch64-pc-windows-msvc" not in recipe_targets(justfile, jobs.get("build-windows-arm64", ("", set()))[1]):
        failures.append("build-windows-arm64's recipes no longer pass --target aarch64-pc-windows-msvc")

    no_x64 = [a for a in arms if not (a.os == "windows" and a.cpu == "x86_64")]
    if not any(v.startswith("build-windows-x64:") for v in violations(workflow, justfile, no_x64, platforms)):
        failures.append("mutation not rejected: the x86_64 Windows rustc arm removed")

    version = next((a.version for a in arms if a.os == "windows"), "1.94.0")
    aarch64_arm = RustcArm(version, "aarch64-pc-windows-msvc", "aarch64", "windows")
    emulated = [a for a in arms if a != aarch64_arm] + [aarch64_arm]
    no_native = copy.deepcopy(platforms)
    no_native["platforms"] = [
        r for r in no_native.get("platforms", []) if not (r.get("platform") == "windows" and r.get("arch") == "aarch64")
    ]
    if not any(v.startswith("build-windows-arm64:") for v in violations(workflow, justfile, emulated, no_native)):
        failures.append("mutation not rejected: an aarch64 rustc arm with only an x64 engine to select it")

    native = copy.deepcopy(no_native)
    native.setdefault("platforms", []).append({"platform": "windows", "arch": "aarch64"})
    passing = [v for v in violations(workflow, justfile, emulated, native) if v.startswith("build-windows-arm64:")]
    if passing:
        failures.append(f"positive control failed: an aarch64 arm and a native engine still rejected: {passing}")
    return failures


def main() -> int:
    reprobuild = reprobuild_root()
    inputs = [reprobuild / RUSTC_PACKAGE, reprobuild / RELEASE_PLATFORMS]
    missing = [str(p) for p in inputs if not p.is_file()]
    if missing:
        print(
            "FAIL: the reprobuild checkout that declares the Windows Rust toolchain is missing "
            f"({', '.join(missing)}); set REPROBUILD_SOURCE_ROOT or check reprobuild out beside this repo",
            file=sys.stderr,
        )
        return 1
    workflow = yaml.safe_load(RELEASE_WORKFLOW.read_text())
    justfile = JUSTFILE.read_text()
    arms = rustc_arms(inputs[0].read_text())
    platforms = json.loads(inputs[1].read_text())
    if not any(a.os == "windows" for a in arms):
        print(f"FAIL: no Windows tarball arm parsed from {inputs[0]}", file=sys.stderr)
        return 1

    failures = self_checks(workflow, justfile, arms, platforms) + violations(workflow, justfile, arms, platforms)
    for line in failures:
        print(f"FAIL: {line}", file=sys.stderr)
    if failures:
        return 1
    print("ok: every Windows release job's Rust targets are carried by the rustc its dev environment realizes")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
