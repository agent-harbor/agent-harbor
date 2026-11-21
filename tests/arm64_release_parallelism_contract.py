#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The arm64 release jobs fit their guests: memory (Linux) and time (Windows).

Windows arm64: the job sets a 1080-minute job timeout (it had GitHub's 360 and
was cancelled at that limit) and raises reprobuild's 1800 s cap on compiling the
repro.nim provider, which the Windows ARM guests exceed (release dry run
43882771512, exit 124).

The Linux arm64 release jobs build with one compiler at a time.

Release dry run 43771904139 lost two arm64 jobs to the kernel OOM killer:
`rustc` for ah_rest_server (signal 9) in build-electron-linux-arm64 and `nix`
(exit 137) in build-docker-arm64, a job removed since with the end-user Docker
image (specs/Packaging.md, "Discontinued: the Docker image"). The guests have 4 vCPUs and ~12 GiB, the
release build peaks at 15.7 GiB with four rustc at once, and one crate alone
needs 10.1 GiB (issues/2026-10-08-linux-arm64-release-builds-fail-in-yarns-
fetch-step.org, "Measured: what the release build needs").

This contract reads the real workflow and Justfile, and pins that each of the
two Linux arm64 jobs sets CARGO_BUILD_JOBS=1 (cargo, run directly by the
Electron job, which also sets CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 because
one rustc at codegen-units=1 was still killed; the Nix jobs get 16 units from
nix/workspace-rust-platform.nix, checked in portable-linux-aarch64-eval-test) and AH_NIX_ARGS with `--max-jobs 1 --cores 1` (nix builds, run
through the Justfile's `nix` variable). It then re-runs the same check on
mutated copies (a cap removed, raised, or the Justfile hook dropped) and
requires each mutation to be rejected, so the check cannot pass vacuously.
No mocks: it parses the files the pipeline runs.
"""

from __future__ import annotations

import copy
from pathlib import Path
import sys

import yaml

ROOT = Path(__file__).resolve().parents[1]
ARM64_JOBS = (
    "build-portable-linux-aarch64",
    "build-electron-linux-arm64",
)


def violations(workflow: dict, justfile: str) -> list[str]:
    found: list[str] = []
    for job in ARM64_JOBS:
        env = (workflow.get("jobs", {}).get(job) or {}).get("env") or {}
        if str(env.get("CARGO_BUILD_JOBS")) != "1":
            found.append(f"{job}: CARGO_BUILD_JOBS must be \"1\", is {env.get('CARGO_BUILD_JOBS')!r}")
        args = str(env.get("AH_NIX_ARGS", "")).split()
        for flag in ("--max-jobs", "--cores"):
            if flag not in args or args[args.index(flag) + 1 : args.index(flag) + 2] != ["1"]:
                found.append(f"{job}: AH_NIX_ARGS must contain `{flag} 1`, is {env.get('AH_NIX_ARGS')!r}")
    electron = (workflow.get("jobs", {}).get("build-electron-linux-arm64") or {}).get("env") or {}
    if str(electron.get("CARGO_PROFILE_RELEASE_CODEGEN_UNITS")) != "16":
        found.append(
            "build-electron-linux-arm64: CARGO_PROFILE_RELEASE_CODEGEN_UNITS must be \"16\", is "
            f"{electron.get('CARGO_PROFILE_RELEASE_CODEGEN_UNITS')!r}"
        )
    win = (workflow.get("jobs", {}).get("build-windows-arm64") or {})
    if win.get("timeout-minutes") != 1080:
        found.append(
            f"build-windows-arm64: timeout-minutes must be 1080, is {win.get('timeout-minutes')!r}"
        )
    compile_cap = str((win.get("env") or {}).get("REPRO_INTERFACE_COMPILE_TIMEOUT_SECONDS", ""))
    if not compile_cap.isdigit() or int(compile_cap) < 5400:
        found.append(
            "build-windows-arm64: REPRO_INTERFACE_COMPILE_TIMEOUT_SECONDS must be at least 5400, "
            f"is {compile_cap!r}"
        )
    if 'env("AH_NIX_ARGS"' not in justfile:
        found.append("Justfile: the `nix` variable does not read AH_NIX_ARGS")
    return found


def mutations(workflow: dict, justfile: str):
    for job in ARM64_JOBS:
        gone = copy.deepcopy(workflow)
        del gone["jobs"][job]["env"]["CARGO_BUILD_JOBS"]
        yield f"{job} without CARGO_BUILD_JOBS", gone, justfile
        raised = copy.deepcopy(workflow)
        raised["jobs"][job]["env"]["AH_NIX_ARGS"] = "--max-jobs 4 --cores 4"
        yield f"{job} with raised nix parallelism", raised, justfile
    no_cgu = copy.deepcopy(workflow)
    del no_cgu["jobs"]["build-electron-linux-arm64"]["env"]["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"]
    yield "build-electron-linux-arm64 without 16 codegen units", no_cgu, justfile
    short = copy.deepcopy(workflow)
    del short["jobs"]["build-windows-arm64"]["timeout-minutes"]
    yield "build-windows-arm64 without a job timeout", short, justfile
    capped = copy.deepcopy(workflow)
    capped["jobs"]["build-windows-arm64"]["env"]["REPRO_INTERFACE_COMPILE_TIMEOUT_SECONDS"] = "1800"
    yield "build-windows-arm64 with reprobuild's default compile cap", capped, justfile
    yield "Justfile ignoring AH_NIX_ARGS", workflow, justfile.replace('env("AH_NIX_ARGS"', 'env("OTHER"')


def main() -> int:
    workflow = yaml.safe_load((ROOT / ".github/workflows/release.yml").read_text())
    justfile = (ROOT / "Justfile").read_text()
    failures = violations(workflow, justfile)
    for name, wf, jf in mutations(workflow, justfile):
        if not violations(wf, jf):
            failures.append(f"mutation not rejected: {name}")
    for line in failures:
        print(f"FAIL: {line}", file=sys.stderr)
    if failures:
        return 1
    print("ok: the arm64 release jobs fit their guests (Linux memory caps, Windows time limits)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
