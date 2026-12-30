#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""No channel moves to a release whose publish job cannot run.

specs/Packaging.md, PKG-AREQ3. Checked by evaluating the `if:` of release.yml's
jobs with GitHub's expression rules (the whitelist walker of
release_linux_arm64_skip_contract.py):

1. For every build leg `publish` requires, the package repositories and the
   Homebrew tap do not move when that leg failed, was cancelled or was skipped.
   `publish` waits for both jobs, so they run before it and must look at the
   legs themselves. The legs are read from the three conditions: `publish`
   requires both jobs, and with them every leg either one requires, so a leg
   added to any of the three is covered without being listed here.
   A job whose artifact `publish` downloads unconditionally is a leg too:
   without the artifact `publish` fails after the channels moved.
   Every `build-` and `verify-` job is such a leg, except the best-effort ones
   (specs/Packaging.md, "What a release requires"): a check that nothing waits
   for cannot hold back the packages it found broken.
2. A condition reads only jobs its job needs: the result of any other job is
   the empty string, so the condition could never hold.
3. The Homebrew tap moves only after build-and-upload-repos succeeded, in a
   republish too. That job installs from the repositories it built; the tap is
   public as soon as its job has run.
4. A republish skips every build and `release-ref-check`. A skipped need skips
   the job that needs it, unless that job's `if:` calls always() or
   cancelled(), so every republish job with a need calls one of them.
5. A cancelled run moves no channel, even when every job it needs had already
   succeeded: always() holds in a cancelled run, `!cancelled()` does not.
6. `just test-release-contracts` knows every contract test of the release
   workflows (tests/release_contracts.py). Checked here because this runs in CI.

Nothing is mocked: the checks read the repository's release.yml.
"""

from __future__ import annotations

import re
import sys
import traceback
from functools import cache
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from release_contracts import list_errors  # noqa: E402
from release_linux_arm64_skip_contract import ARM64, holds, jobs as parse_jobs  # noqa: E402
from release_linux_arm64_skip_contract import release_context as parse_context  # noqa: E402
from release_publishing_scope_contract import REPUBLISH  # noqa: E402

# The jobs that move a public channel and that `publish` waits for.
MOVE_FIRST = ("build-and-upload-repos", "stage-homebrew-tap-release-assets")
# Anti-vacuity: the search must find at least these legs.
KNOWN_LEGS = {
    "build-linux", "build-portable-linux-aarch64", "build-electron-linux-x64", "build-electron-linux-arm64",
    "verify-electron-linux", "build-macos", "build-windows-x64", "release-fleet-names-gate",
    "generate-install-script",
}
# A release goes out without these.
BEST_EFFORT = {"build-windows-arm64"}
# A release does not run these: they try something a release does for real.
DRY_RUN_ONLY = {"verify-linux-repo-signing"}
NOT_BUILT = ("failure", "cancelled", "skipped")
# success() is a status function too, but it is false when a need was skipped.
SURVIVES_A_SKIP = re.compile(r"\b(?:always|cancelled)\(\)")
RESULT = re.compile(r"\bneeds\.([A-Za-z0-9_-]+)\.")


@cache
def jobs() -> dict:
    """release.yml's jobs, parsed once: these checks evaluate many cases."""
    return parse_jobs()


@cache
def release(skip: str) -> dict[str, str]:
    return parse_context(skip, {})


def release_context(skip: str, results: dict[str, str]) -> dict[str, str]:
    """A tag-push release in which `results` replace the other jobs' success."""
    return release(skip) | {f"needs.{name}.result": result for name, result in results.items()}


def needs(job: dict) -> list[str]:
    value = job.get("needs", [])
    return [value] if isinstance(value, str) else list(value)


def artifact_step(step: dict, action: str) -> bool:
    return str(step.get("uses", "")).startswith(f"actions/{action}-artifact@")


def unconditional_downloads() -> set[str]:
    """The jobs whose artifacts `publish` downloads in steps without an `if:`."""
    all_jobs = jobs()
    wanted = {step["with"]["name"] for step in all_jobs["publish"]["steps"]
              if artifact_step(step, "download") and "if" not in step}
    makers = {name: {str((step.get("with") or {}).get("name")) for step in job.get("steps", [])
                     if artifact_step(step, "upload")} for name, job in all_jobs.items()}
    lost = {artifact for artifact in wanted if not any(artifact in made for made in makers.values())}
    assert wanted and not lost, f"no job uploads {sorted(lost)}, or publish downloads nothing"
    return {name for name, made in makers.items() if made & wanted}


def required_legs() -> set[str]:
    """The build legs without which `publish` does not run: those it requires
    itself, and those required by a job in MOVE_FIRST, which it requires."""
    all_jobs = jobs()
    legs = set()
    for name in ("publish", *MOVE_FIRST):
        condition = all_jobs[name]["if"]
        legs |= {need for need in needs(all_jobs[name]) if need not in MOVE_FIRST
                 and not holds(condition, release_context("", {need: "failure"}))}
    for name in MOVE_FIRST:
        assert not holds(all_jobs["publish"]["if"], release_context("", {name: "failure"})), \
            f"publish runs with {name} failed, so its legs are not required"
    legs |= unconditional_downloads()
    assert KNOWN_LEGS <= legs, f"the search missed {sorted(KNOWN_LEGS - legs)}"
    return legs


# A tag push, and a dispatch on a tag with dry_run=false, with the variable off and on.
EVENTS = ("push", "workflow_dispatch")
SKIPS = ("", "true")


def a_failed_leg_leaves_the_channels_unchanged() -> None:
    all_jobs = jobs()
    moved = []
    for name in (*MOVE_FIRST, "publish"):
        condition = all_jobs[name]["if"]
        for event in EVENTS:
            for skip in SKIPS:
                def runs(results: dict[str, str]) -> bool:
                    return holds(condition, release_context(skip, results) | {"github.event_name": event})
                assert runs({}), f"{name} does not run when every leg succeeded ({event})"
                for leg in sorted(required_legs() & set(needs(all_jobs[name]))):
                    for result in NOT_BUILT:
                        excused = skip and leg in ARM64 and result == "skipped"
                        if runs({leg: result}) and not excused:
                            moved.append(f"{name} runs with {leg} {result} ({event}, skip variable {skip!r})")
        missing = required_legs() - set(needs(all_jobs[name]))
        assert not missing, f"{name} does not need {sorted(missing)}"
    assert not moved, "; ".join(moved)


def every_build_and_check_is_required() -> None:
    found = {name for name in jobs() if name.startswith(("build-", "verify-"))}
    not_run = {name for name in found if "inputs.dry_run" in str(jobs()[name].get("if"))
               and not any(holds(jobs()[name]["if"], release_context(skip, {}) | {"github.event_name": event})
                           for event in EVENTS for skip in SKIPS)}
    assert not_run == DRY_RUN_ONLY, f"a release does not run {sorted(not_run)}; is each a dry-run check?"
    expected = found - DRY_RUN_ONLY - set(MOVE_FIRST) - BEST_EFFORT
    assert "verify-electron-linux" in expected and BEST_EFFORT <= set(jobs()), "the search finds no jobs (vacuous)"
    ignored = expected - required_legs()
    assert not ignored, f"a release is published although these jobs failed: {sorted(ignored)}"


def the_channels_accept_the_same_skipped_arm64_legs_as_publish() -> None:
    all_jobs = jobs()
    for name in (*MOVE_FIRST, "publish"):
        assert holds(all_jobs[name]["if"], release_context("true", dict.fromkeys(ARM64, "skipped"))), \
            f"{name} does not run with the arm64 jobs skipped by the variable"


def no_leg_hides_its_failure() -> None:
    """A job with continue-on-error counts as successful when it failed."""
    all_jobs = jobs()
    hidden = [name for name in sorted(required_legs() | set(MOVE_FIRST)) if "continue-on-error" in all_jobs[name]]
    assert not hidden, f"continue-on-error hides a failure of {hidden}"


def windows_arm64_stays_best_effort() -> None:
    all_jobs = jobs()
    for name in (*MOVE_FIRST, "publish"):
        assert holds(all_jobs[name]["if"], release_context("", {"build-windows-arm64": "failure"})), \
            f"{name} does not run when only Windows arm64 failed"


def conditions_read_only_needed_jobs() -> None:
    for name, job in jobs().items():
        unknown = set(RESULT.findall(str(job.get("if", "")))) - set(needs(job))
        assert not unknown, f"{name}'s `if:` reads {sorted(unknown)}, which it does not need"


def no_republish_job_is_skipped_with_the_builds() -> None:
    all_jobs = jobs()
    silent = [name for name in sorted(REPUBLISH)
              if needs(all_jobs[name]) and not SURVIVES_A_SKIP.search(str(all_jobs[name].get("if", "")))]
    assert not silent, f"a republish skips these jobs because a job they need is skipped: {silent}"


def the_tap_moves_only_after_the_repositories() -> None:
    condition = jobs()["stage-homebrew-tap-release-assets"]["if"]
    republish = {"inputs.republish_tag": "v0.6.29", "github.ref": "refs/heads/release/0.6.30",
                 "github.event_name": "workflow_dispatch"}
    cases = [(f"a {event} with the skip variable {skip!r}", release_context(skip, {}) | {"github.event_name": event})
             for event in EVENTS for skip in SKIPS]
    cases.append(("a republish", release_context("", dict.fromkeys(jobs(), "skipped")) | republish))
    for what, context in cases:
        for result in ("success", *NOT_BUILT):
            runs = holds(condition, context | {"needs.build-and-upload-repos.result": result})
            assert runs == (result == "success"), f"in {what} the tap job runs={runs} with build-and-upload-repos {result}"


def a_cancelled_run_moves_no_channel() -> None:
    all_jobs = jobs()
    republish = {"inputs.republish_tag": "v0.6.29", "github.event_name": "workflow_dispatch"}
    moved = []
    for name in sorted(REPUBLISH | {*MOVE_FIRST, "deploy-install-script", "publish"}):
        condition = all_jobs[name]["if"]
        ran = False
        for what, inputs in (("a release", {}), ("a republish", republish)):
            context = release_context("", {}) | inputs
            if not holds(condition, context):
                continue
            ran = True
            if holds(condition, context | {"cancelled()": "true"}):
                moved.append(f"{name} in {what}")
        assert ran, f"{name} runs in neither a release nor a republish (vacuous)"
    assert not moved, f"a cancelled run still runs {moved}"


def the_local_run_knows_every_release_contract() -> None:
    errors = list_errors()
    assert not errors, "tests/release_contracts.py: " + "; ".join(errors)


def main() -> int:
    failed = 0
    for case in (a_failed_leg_leaves_the_channels_unchanged,
                 every_build_and_check_is_required,
                 the_channels_accept_the_same_skipped_arm64_legs_as_publish,
                 no_leg_hides_its_failure,
                 windows_arm64_stays_best_effort,
                 conditions_read_only_needed_jobs,
                 no_republish_job_is_skipped_with_the_builds,
                 the_tap_moves_only_after_the_repositories,
                 a_cancelled_run_moves_no_channel,
                 the_local_run_knows_every_release_contract):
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
