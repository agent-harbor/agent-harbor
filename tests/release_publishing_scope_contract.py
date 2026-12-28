#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Only a release tag publishes, and a dry run writes nothing outside its run.

specs/Packaging.md, "What a dry run may write". Checked by evaluating the
`if:` of every publishing job of release.yml with GitHub's expression rules
(the whitelist walker of release_linux_arm64_skip_contract.py), with every
job it needs successful:

1. A dry run, on a branch or on a tag, runs no publishing job. With
   `stage_windows_feed` set it runs stage-windows-dry-run and nothing else;
   the input is off by default and does nothing outside a dry run.
2. A dispatch on a branch with dry_run=false publishes nothing.
3. A release tag still runs every publishing job, and `republish_tag`,
   dispatched on a branch, still runs its own.

The publishing jobs are found by what their steps run (the pattern of
release_fleet_names_test.py, and CALLS), so a new one is covered without being
listed as long as it uses one of those commands.
Nothing is mocked: the checks read the repository's release.yml.
"""

from __future__ import annotations

import re
import sys
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import yaml  # noqa: E402
from release_fleet_names_test import PUBLISHES  # noqa: E402
from release_linux_arm64_skip_contract import RELEASE, holds, jobs, release_context  # noqa: E402

STAGING = "stage-windows-dry-run"
# Publishing through a `just` recipe, a script or a reusable workflow, which
# PUBLISHES cannot see into.
CALLS = re.compile(r"\bjust (?:upload|publish|deploy|stage)-|stage-homebrew-tap|nixpkgs-package-bump\.yml")
REPUBLISH = {"build-and-upload-repos", "stage-homebrew-tap-release-assets", "republish-windows", "nixpkgs-package-bump"}
RELEASE_JOBS = {"publish", "build-and-upload-repos", "deploy-install-script", "stage-homebrew-tap-release-assets",
                "nixpkgs-package-bump"}


def publishers() -> set[str]:
    all_jobs = jobs()
    found = {name for name, job in all_jobs.items()
             if CALLS.search(job.get("uses", ""))
             or any(PUBLISHES.search(step.get("run", "")) or CALLS.search(step.get("run", ""))
                    or "action-gh-release" in step.get("uses", "") for step in job.get("steps", []))}
    # Anti-vacuity: the search must find at least the jobs known to publish.
    known = RELEASE_JOBS | REPUBLISH | {STAGING}
    assert known <= found, f"the search missed {sorted(known - found)}"
    return found


def running(**overrides: str) -> set[str]:
    """The publishing jobs that run in a dispatch or tag push, all needs successful."""
    context = release_context("", {}) | {"inputs.stage_windows_feed": "",
                                           "needs.build-windows-x64.outputs.signed": ""}
    context |= {key.replace("__", "."): value for key, value in overrides.items()}
    if context["inputs.republish_tag"]:
        # A republish builds nothing: every job it does not run is skipped.
        context |= {key: "skipped" for key in context if key.endswith(".result")}
        context |= {f"needs.{name}.result": "success" for name in REPUBLISH}
    all_jobs = jobs()
    return {name for name in publishers() if holds(all_jobs[name].get("if", "always()"), context)}


BRANCH = {"github__ref": "refs/heads/agents", "github__event_name": "workflow_dispatch"}
TAG_DISPATCH = {"github__ref": "refs/tags/v0.6.29", "github__event_name": "workflow_dispatch"}


def a_dry_run_publishes_nothing_unless_it_asks_for_staging() -> None:
    for where in (BRANCH, TAG_DISPATCH):
        got = running(**where, inputs__dry_run="true")
        assert not got, f"a dry run on {where['github__ref']} runs {sorted(got)}"
        got = running(**where, inputs__dry_run="true", inputs__stage_windows_feed="true")
        assert got == {STAGING}, f"a dry run with stage_windows_feed runs {sorted(got)}"
    inputs = yaml.load(RELEASE.read_text(), Loader=yaml.BaseLoader)["on"]["workflow_dispatch"]["inputs"]
    assert inputs["stage_windows_feed"]["default"] == "false", "stage_windows_feed is not off by default"
    assert inputs["dry_run"]["default"] == "true", "dry_run is not on by default"
    # A string input 'false' is true in an expression.
    for name in ("stage_windows_feed", "dry_run"):
        assert inputs[name]["type"] == "boolean", f"{name} is not a boolean"


def a_branch_publishes_nothing() -> None:
    for staging in ("", "true"):
        got = running(**BRANCH, inputs__stage_windows_feed=staging)
        assert not got, f"a dispatch on a branch with dry_run=false runs {sorted(got)}"


def no_condition_is_always_true() -> None:
    """Text around `${{ }}`, such as the newline `if: >` keeps, makes a string, and that is true."""
    for name, job in jobs().items():
        for where, step in [(name, job)] + [(f"{name}: {s.get('name')}", s) for s in job.get("steps", [])]:
            condition = str(step.get("if", ""))
            if "${{" in condition:
                assert condition.startswith("${{") and condition.endswith("}}"), f"{where}: always true: {condition!r}"


def a_release_tag_and_a_republish_still_publish() -> None:
    got = running()
    assert got == RELEASE_JOBS, f"a release tag runs {sorted(got)}, not {sorted(RELEASE_JOBS)}"
    got = running(**BRANCH, inputs__republish_tag="v0.6.29")
    assert got == REPUBLISH, f"republish_tag runs {sorted(got)}, not {sorted(REPUBLISH)}"
    # dry_run is on by default, so a dispatch that sets only republish_tag has both.
    got = running(**BRANCH, inputs__republish_tag="v0.6.29", inputs__dry_run="true")
    assert not got, f"a dry run of republish_tag runs {sorted(got)}"


def main() -> int:
    failed = 0
    for case in (a_dry_run_publishes_nothing_unless_it_asks_for_staging, a_branch_publishes_nothing,
                 no_condition_is_always_true, a_release_tag_and_a_republish_still_publish):
        try:
            case()
        except Exception:
            failed += 1
            traceback.print_exc()
            print(f"FAIL {case.__name__}")
        else:
            print(f"PASS {case.__name__}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
