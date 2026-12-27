#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A dry run signs the Linux repositories as a release does, and keeps nothing.

specs/Packaging.md, "The release key and its keyring package". Checked against
release.yml; tests/build-signed-linux-repos-test runs the script itself.

1. The dry-run job and the release job sign in the same step: same script, same
   arguments, same secrets. So a dry run fails when the release would.
2. No other step gets a GPG secret, and the step after it removes the key.
3. The dry-run job runs in every dry run whose packages were built, and never
   otherwise. It runs on a fresh runner, verifies the result, uploads nothing
   and deletes it.
"""

from __future__ import annotations

import re
import sys
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import yaml  # noqa: E402
from release_fleet_names_test import PUBLISHES  # noqa: E402
from release_linux_arm64_skip_contract import RELEASE, ROOT, holds, jobs, release_context  # noqa: E402

DRY, REAL = "verify-linux-repo-signing", "build-and-upload-repos"
SIGN, REMOVE = "Sign the APT and YUM repositories", "Remove the repository signing key"
SCRIPT = "./scripts/build-signed-linux-repos.sh"
DRY_RUN = {"inputs.dry_run": "true", "github.ref": "refs/heads/agents", "github.event_name": "workflow_dispatch"}


def named(job: str) -> list[str]:
    return [s.get("name", "") for s in jobs()[job]["steps"]]


def both_jobs_sign_in_the_same_step() -> None:
    for job in (DRY, REAL):
        steps, at = jobs()[job]["steps"], named(job).index(SIGN)
        assert steps[at] == {
            "name": SIGN, "run": f"{SCRIPT} dist/packages dist/apt-repo dist/yum-repo",
            "env": {k: "${{ secrets.%s }}" % k for k in ("GPG_SIGNING_KEY", "GPG_KEY_ID", "GPG_PASSPHRASE")}}, job
        assert steps[at + 1] == {"name": REMOVE, "if": "always()", "run": f"{SCRIPT} --remove-key"}, job


def only_that_step_gets_the_key() -> None:
    workflow = yaml.load(RELEASE.read_text(), Loader=yaml.BaseLoader)
    holders = [(name, s.get("name")) for name, job in workflow["jobs"].items() for s in job.get("steps", [])
               if "secrets.GPG_" in str(s)]
    assert sorted(holders) == [(REAL, SIGN), (DRY, SIGN)], holders
    for job in workflow["jobs"].values():
        job.pop("steps", None)
    assert "secrets.GPG_" not in str(workflow), "the key reaches a whole job"
    called = [job["uses"] for job in workflow["jobs"].values() if job.get("uses")]
    assert called, "the search for called workflows is stale"
    for path in called:
        assert path.startswith("./") and "GPG_" not in (ROOT / path).read_text(), f"{path} uses the key"


def the_key_never_goes_through_a_here_string() -> None:
    """bash writes a long here-string to a temporary file outside the GnuPG home."""
    script = (ROOT / SCRIPT).read_text()
    uses = [line for line in script.splitlines() if "signing_key}" in line]
    assert uses and not any("<<" in line for line in uses), uses


def the_dry_run_job_runs_only_in_a_dry_run() -> None:
    job, release = jobs()[DRY], release_context("", {})
    assert job["needs"] == "build-linux"
    assert holds(job["if"], release | DRY_RUN), "a dry run does not check the key"
    assert not holds(job["if"], release), "it runs in a release"
    assert not holds(job["if"], release | DRY_RUN | {"inputs.dry_run": ""}), "it runs on a branch that publishes nothing"
    assert not holds(job["if"], release | DRY_RUN | {"needs.build-linux.result": "skipped"}), "it runs without packages"
    assert "continue-on-error" not in str(job), "a refused key does not fail the dry run"


def the_dry_run_job_verifies_and_keeps_nothing() -> None:
    job, names = jobs()[DRY], named(DRY)
    assert job["runs-on"] == ["self-hosted", "linux", "x64", "ephemeral"], job["runs-on"]
    assert job["permissions"] == {"contents": "read", "actions": "read"}, job["permissions"]
    for step in job["steps"]:
        assert "upload" not in step.get("uses", "") and "cache" not in step.get("uses", ""), step
        assert not PUBLISHES.search(step.get("run", "")) and "upload" not in step.get("run", ""), step
    given = set(re.findall(r"secrets\.(\w+)", str(job)))
    assert given == {"GPG_SIGNING_KEY", "GPG_KEY_ID", "GPG_PASSPHRASE", "ATTIC_PULL_TOKEN"}, given
    for repo in ("apt", "yum"):
        step = next(s for s in job["steps"] if s.get("run") == f"./scripts/verify-{repo}-repo.sh --skip-gui dist/{repo}-repo")
        assert "if" not in step and names.index(step["name"]) > names.index(REMOVE), step
    assert job["steps"][-1] == {"name": "Delete the signed repositories", "if": "always()",
                                "run": "rm -rf dist/apt-repo dist/yum-repo"}


def main() -> int:
    failed = 0
    for case in (both_jobs_sign_in_the_same_step, only_that_step_gets_the_key, the_key_never_goes_through_a_here_string,
                 the_dry_run_job_runs_only_in_a_dry_run, the_dry_run_job_verifies_and_keeps_nothing):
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
