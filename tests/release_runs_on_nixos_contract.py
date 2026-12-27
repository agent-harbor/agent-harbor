#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Every release job that needs nix asks for a runner that has it.

`[self-hosted, linux, x64]` matches both the NixOS bare-metal runners and the
generic ephemeral pool, which has no nix. A job that needs nix must say so
with the `nixos` label, which only the bare-metal runners carry
(metacraft-labs/infra docs/runbooks/Ephemeral-Runner-Fleet.runbook.md,
"Consequence for `runs-on`": landing on the pool "is not a queueing delay —
it is a different machine, without nix"). In release dry run 49976735281,
ten of the eleven test-distro legs landed on that pool. The release jobs that
call nix happened to land on NixOS hosts. A release must not depend on that
luck (agent-upgrades, 2026-12-17).

A job needs nix when a step runs `nix`, `just` (its recipes and the
Justfile's shell, scripts/nix-env.sh, call nix), or
scripts/ci-reclaim-nix-store.sh, or when it uses a setup-nix action. For
each such job in the release workflows (release.yml, publish-release.yml and
the reusable workflows release.yml calls), the runner label set its
self-hosted branch names must:

- for Linux (`linux` in it): include `nixos`, or `ephemeral` (a fresh guest per
  job) with nix installed in the job itself by the setup-nix action;
- for macOS: include `nix-darwin`;
- for an ephemeral single-label pool with no nix baked in (eph-linux-arm64):
  install nix in the job itself with the setup-nix action;
- for Windows: call no `nix` directly (its `just` recipes run under
  `repro exec`, the Justfile's windows-shell).

A `runs-on` that switches on `vars.CI_RUNNER_MODE` is checked on its
self-hosted branch; GitHub-hosted runners are out of scope.

The YAML is parsed with PyYAML's BaseLoader (so `on:` stays a string key).
Nothing is mocked: the checks read the repository's workflows.
"""

from __future__ import annotations

import json
import re
import sys
import traceback
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github/workflows"
ENTRY = ("release.yml", "publish-release.yml")
CALLS_NIX = re.compile(r"(^|[\s;&|(`])(nix|just)(\s|$)|ci-reclaim-nix-store\.sh", re.M)
SETUP_NIX = re.compile(r"/setup-nix@")
DIRECT_NIX = re.compile(r"(^|[\s;&|(`])nix(\s|$)", re.M)


def load(name: str) -> dict:
    return yaml.load((WORKFLOWS / name).read_text(), Loader=yaml.BaseLoader)["jobs"]


def release_workflows() -> list[str]:
    """The entry workflows and every local reusable workflow they call."""
    names = list(ENTRY)
    for name in ENTRY:
        for job in load(name).values():
            uses = job.get("uses", "")
            if uses.startswith("./.github/workflows/"):
                called = uses.rsplit("/", 1)[-1]
                if called not in names:
                    names.append(called)
    return names


def self_hosted_labels(runs_on) -> list[str] | None:
    """The label set of the self-hosted branch, lowercased; None when not self-hosted."""
    if isinstance(runs_on, list):
        labels = runs_on
    elif "${{" in runs_on:
        found = re.search(r"fromJSON\('(\[[^']*\])'\)", runs_on)
        if found:
            labels = json.loads(found.group(1))
        else:
            single = re.search(r"\|\|\s*'([^']+)'\s*}}", runs_on)
            assert single, f"cannot read the self-hosted branch of runs-on: {runs_on}"
            labels = [single.group(1)]
    else:
        labels = [runs_on]
    labels = [label.lower() for label in labels]
    if labels[0] != "self-hosted" and not labels[0].startswith("eph-"):
        return None
    return labels


def needs_nix(job: dict) -> bool:
    steps = job.get("steps", [])
    return any(CALLS_NIX.search(s.get("run", "")) for s in steps) or \
        any(SETUP_NIX.search(s.get("uses", "")) for s in steps)


def nix_jobs() -> list[tuple[str, str, dict]]:
    found = []
    for name in release_workflows():
        for job_name, job in load(name).items():
            if "runs-on" in job and needs_nix(job):
                found.append((name, job_name, job))
    return found


def every_job_that_needs_nix_asks_for_it() -> None:
    jobs = nix_jobs()
    # Anti-vacuity: the release builds, gates and publishers all call nix.
    assert len(jobs) >= 12, f"only {len(jobs)} release jobs found to need nix: the detection is stale"
    wrong = []
    for workflow, job_name, job in jobs:
        labels = self_hosted_labels(job["runs-on"])
        where = f"{workflow}:{job_name} ({job['runs-on']})"
        if labels is None:
            wrong.append(f"{where}: not a self-hosted runner this contract can read")
        elif "linux" in labels and "ephemeral" in labels:
            if not any(SETUP_NIX.search(s.get("uses", "")) for s in job.get("steps", [])):
                wrong.append(f"{where}: a fresh guest, and the job does not install nix")
        elif "linux" in labels:
            if "nixos" not in labels:
                wrong.append(f"{where}: needs nix but does not ask for `nixos`")
        elif "macos" in labels or "nix-darwin" in labels or "aarch64-darwin" in labels:
            if "nix-darwin" not in labels:
                wrong.append(f"{where}: needs nix but does not ask for `nix-darwin`")
        elif "windows" in labels or labels[0].startswith("eph-win-"):
            # Windows has no nix: its `just` recipes run under `repro exec`
            # (the Justfile's windows-shell), so only a direct `nix` is wrong.
            if any(DIRECT_NIX.search(s.get("run", "")) for s in job.get("steps", [])):
                wrong.append(f"{where}: a Windows job calls nix, which Windows runners do not have")
        elif len(labels) == 1 and labels[0].startswith("eph-linux-"):
            if not any(SETUP_NIX.search(s.get("uses", "")) for s in job.get("steps", [])):
                wrong.append(f"{where}: an ephemeral pool with no nix, and the job does not install it")
        else:
            wrong.append(f"{where}: unrecognised runner labels {labels}")
    assert not wrong, "release jobs that need nix may land without it:\n  " + "\n  ".join(wrong)


def main() -> int:
    try:
        every_job_that_needs_nix_asks_for_it()
    except Exception:
        traceback.print_exc()
        print("FAIL every_job_that_needs_nix_asks_for_it")
        return 1
    print("PASS every_job_that_needs_nix_asks_for_it")
    return 0


if __name__ == "__main__":
    sys.exit(main())
