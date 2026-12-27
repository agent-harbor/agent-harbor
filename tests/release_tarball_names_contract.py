#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The portable and static tarballs get a file name from any release ref.

specs/Packaging.md, "What a dry run may write". A dry run can start from a
branch such as release/0.6.29, whose name holds a slash. release.yml names the
tarballs after the ref, in one step per job. Checked by running that step as
the workflow writes it:

1. A tag gives its version, a branch its name, and a slash becomes a hyphen.
2. Every later step of the job names a tarball by that value alone.
3. No other step that a branch dispatch can start uses the ref's name, except
   the macOS version step, which accepts only a version, and the summary,
   which prints it.
"""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
import traceback
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from release_linux_arm64_skip_contract import holds, jobs, release_context  # noqa: E402

NAMING = "Name the tarballs after the release ref"
NAMES = {"v0.6.29": "0.6.29", "agents": "agents", "release/0.6.29": "release-0.6.29"}
# Commands that take the version or a tarball's name, in each job.
USES = {"build-linux": 4, "build-portable-linux-aarch64": 3}
REF_NAMES = ("GITHUB_REF_NAME", "github.ref_name", "GITHUB_HEAD_REF")


def the_step_names_each_ref() -> None:
    for job in USES:
        step = next(s for s in jobs()[job]["steps"] if s.get("name") == NAMING)
        assert set(step) == {"name", "run"}, step
        for ref, expected in NAMES.items():
            with tempfile.TemporaryDirectory() as tmp:
                out = Path(tmp, "env")
                subprocess.run(["bash", "-e", "-c", step["run"]], check=True, timeout=30,
                               env=dict(os.environ, GITHUB_REF_NAME=ref, GITHUB_ENV=str(out)))
                assert out.read_text() == f"TARBALL_VERSION={expected}\n", (job, ref, out.read_text())


def later_steps_use_that_name() -> None:
    for job, uses in USES.items():
        steps = jobs()[job]["steps"]
        at = [s.get("name") for s in steps].index(NAMING)
        assert not any("TARBALL_VERSION" in str(s) for s in steps[:at]), job
        assert "tarball" in steps[at + 1]["name"].lower(), "the name is made directly before its first use"
        later = "\n".join(s.get("run", "") for s in steps[at + 1:])
        assert later.count("${TARBALL_VERSION}") == uses, (job, later.count("${TARBALL_VERSION}"))


def no_branch_name_reaches_a_command() -> None:
    dry = release_context("", {}) | {"inputs.dry_run": "true", "github.ref": "refs/heads/release/0.6.29",
                                     "github.event_name": "workflow_dispatch", "inputs.stage_windows_feed": "true",
                                     "needs.build-windows-x64.outputs.signed": ""}
    found = []
    for name, job in jobs().items():
        if "steps" not in job or not holds(job.get("if", "always()"), dry):
            continue
        for step in job["steps"]:
            if any(ref in str(step) for ref in REF_NAMES) and holds(step.get("if", "always()"), dry):
                found.append((name, step.get("name")))
    harmless = [("build-macos", "Resolve build version"), ("dry-run-summary", "Generate dry-run summary")]
    assert sorted(found) == sorted([(job, NAMING) for job in USES] + harmless), found


def main() -> int:
    failed = 0
    for case in (the_step_names_each_ref, later_steps_use_that_name, no_branch_name_reaches_a_command):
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
