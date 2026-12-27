#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The install script's distribution test runs nightly and on release dry runs, not on every PR.

Operator decision H2 (a), Zahary Karadjov, 2026-11-25 (bpp-answers-2026-11-25.md;
bpp-m2p-decisions-question.md). Since BPP-M2p retired `--variant`, the test
(tests/install-script-distro-test/distro-test.sh) installs the full
`agent-harbor`, with its desktop dependencies, from the production
repositories in each distribution's container. On every pull request that is
a heavy job against packages the pull request did not build, so it moved out
of nix-ci.yml into .github/workflows/install-script-distro-test.yml, which:

* runs on a schedule (nightly) against `dev`, the mainline, since a scheduled
  run otherwise checks out the default branch (`stable`), which changes only
  at a promotion
  (https://docs.github.com/en/actions/writing-workflows/choosing-when-your-workflow-runs/events-that-trigger-workflows#schedule);
* can be dispatched by hand, with the distributions to test;
* is a reusable workflow (`workflow_call`) that release.yml calls on a dry
  run only, and public-channels-gate.yml after a release with the keyrings
  required and the release's tag checked out;
* has no push, pull_request or merge_group trigger.

nix-ci.yml keeps no distro job and does not run distro-test.sh. The YAML is
parsed (PyYAML's BaseLoader, so `on:` stays a string key); nothing is mocked.
"""

from __future__ import annotations

import sys
import traceback
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github/workflows"
DISTRO = "install-script-distro-test.yml"
HARNESS = "tests/install-script-distro-test/distro-test.sh"


def load(name: str) -> dict:
    return yaml.load((WORKFLOWS / name).read_text(encoding="utf-8"), Loader=yaml.BaseLoader)


def steps_text(job: dict) -> str:
    return "\n".join(str(step.get("run", "")) + str(step.get("with", "")) for step in job.get("steps", []))


def distro_workflow_runs_nightly_dispatched_and_called_only():
    assert (WORKFLOWS / DISTRO).is_file(), f"{DISTRO} does not exist"
    workflow = load(DISTRO)
    triggers = workflow["on"]
    assert set(triggers) == {"schedule", "workflow_dispatch", "workflow_call"}, sorted(triggers)
    crons = [entry["cron"] for entry in triggers["schedule"]]
    assert len(crons) == 1, crons
    minute, hour, day, month, weekday = crons[0].split()
    assert (day, month, weekday) == ("*", "*", "*"), f"not nightly: {crons[0]}"
    assert "distros" in triggers["workflow_dispatch"]["inputs"], "dispatch lost its distros input"
    assert "distros" in triggers["workflow_call"]["inputs"], "workflow_call has no distros input"
    jobs = workflow["jobs"]
    runner = [name for name, job in jobs.items() if f"{HARNESS} run" in steps_text(job)]
    assert runner, f"{DISTRO} does not run {HARNESS}"
    for name in runner:
        checkout = next(step for step in jobs[name]["steps"] if str(step.get("uses", "")).startswith("actions/checkout"))
        ref = checkout.get("with", {}).get("ref", "")
        assert "schedule" in ref and "'dev'" in ref, f"{name}: a scheduled run does not test dev ({ref!r})"


def nix_ci_has_no_distro_job():
    workflow = load("nix-ci.yml")
    for name, job in workflow["jobs"].items():
        assert HARNESS not in steps_text(job), f"nix-ci.yml job {name} still runs the distro test"
        assert "test-distro" not in job.get("needs", []), f"nix-ci.yml job {name} still needs test-distro"
    assert "test-distro" not in workflow["jobs"], "nix-ci.yml still has test-distro"


def release_dry_run_calls_the_distro_test():
    jobs = load("release.yml")["jobs"]
    callers = {name: job for name, job in jobs.items() if job.get("uses") == f"./.github/workflows/{DISTRO}"}
    assert len(callers) == 1, f"release.yml calls {DISTRO} from {sorted(callers)}"
    (name, job), = callers.items()
    condition = job.get("if", "")
    assert "inputs.dry_run" in condition and "!inputs.dry_run" not in condition, (
        f"release.yml {name} must run on dry runs only, its if is {condition!r}"
    )


def the_check_after_a_release_requires_the_keyrings():
    workflow = load(DISTRO)
    keyring = workflow["on"]["workflow_call"]["inputs"].get("keyring")
    assert keyring and keyring.get("default") == "auto", f"workflow_call needs a keyring input defaulting to auto: {keyring}"
    runner = [job for job in workflow["jobs"].values() if f"{HARNESS} run" in steps_text(job)]
    for job in runner:
        step = next(step for step in job["steps"] if f"{HARNESS} run" in str(step.get("run", "")))
        assert "inputs.keyring" in str(step.get("env", {}).get("DISTRO_TEST_KEYRING", "")), "the keyring input does not reach the harness"
    gate = load("public-channels-gate.yml")["jobs"]
    callers = [job for job in gate.values() if job.get("uses") == f"./.github/workflows/{DISTRO}"]
    assert len(callers) == 1, f"public-channels-gate.yml calls {DISTRO} {len(callers)} times"
    assert callers[0].get("with", {}).get("keyring") == "required", "after a release the keyrings must be required"
    assert callers[0].get("with", {}).get("ref") == "refs/tags/${{ inputs.tag }}", "after a release the tag's script is tested"
    assert "ref" in workflow["on"]["workflow_call"]["inputs"], "workflow_call has no ref input"
    for job in runner:
        checkout = next(step for step in job["steps"] if str(step.get("uses", "")).startswith("actions/checkout"))
        assert "inputs.ref" in checkout.get("with", {}).get("ref", ""), "the ref input does not reach the checkout"


def main() -> int:
    failed = 0
    for case in (distro_workflow_runs_nightly_dispatched_and_called_only, nix_ci_has_no_distro_job,
                 release_dry_run_calls_the_distro_test, the_check_after_a_release_requires_the_keyrings):
        try:
            case()
        except Exception:
            failed += 1
            traceback.print_exc()
            print(f"FAIL {case.__name__}")
        else:
            print(f"PASS {case.__name__}")
    print(f"Install script distro schedule contract {'FAILED' if failed else 'passed'}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
