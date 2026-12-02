#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""No workflow hands repro a REPROBUILD_* path with a `..` segment.

repro v0.2.10 and later normalize the paths they are given and refuse one
that still carries a `..` segment ("normalized path must not contain '..'").
release.yml's Windows x64 job set
`REPROBUILD_REPO_ROOT: ${{ github.workspace }}/../reprobuild` in its job
`env:`, and the v0.6.17 release dry run (run 41732659870) failed in "Set up the
Reprobuild dev environment" before building anything. Newer reprobuild folds
such paths, but a release must not depend on which repro a job happens to pin,
so the workflows pass an already-absolute path instead.

This contract pins that across ALL workflow files:

* no REPROBUILD_* value in a workflow, job or step `env:` mapping has a `..`
  segment, in either separator spelling;
* no `run:` script writes a REPROBUILD_* assignment with a `..` segment (the
  `"NAME=value" >> $GITHUB_ENV` form), which would reach every later step
  just like a job `env:` entry;
* each job in EXPORT_BEFORE_REPRO_JOBS exports REPROBUILD_REPO_ROOT through
  GITHUB_ENV in a step that runs before its first repro setup action, so
  deleting that step to "fix" a failure cannot silently leave repro without
  the sibling root it was given before.

`mutation_suite` applies each regression to the real workflow text and
requires the contract to reject it.
"""

from __future__ import annotations

from pathlib import Path
import re
import sys
from typing import Any

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = ROOT / ".github" / "workflows"

VARIABLE_PREFIX = "REPROBUILD_"
# A `..` path segment: bounded by a separator or the end of the value on both
# sides, so `foo..bar` and `v0.2..` style text inside a name are not matched.
DOTDOT_SEGMENT = re.compile(r"(?:^|[\\/])\.\.(?:[\\/]|$)")
# `REPROBUILD_X=value` as a run script writes it to GITHUB_ENV. The value ends
# at whitespace or a closing quote.
SCRIPT_ASSIGNMENT = re.compile(r"\b(REPROBUILD_[A-Z0-9_]+)=([^\s\"']*)")

# Jobs whose repro setup actions need REPROBUILD_REPO_ROOT before the
# reprobuild sibling exists. Each must export it in an earlier step.
EXPORT_BEFORE_REPRO_JOBS = (("release.yml", "build-windows-x64"),)
# The workflows run these from a checkout of metacraft-github-actions at the
# `mga-ref` dispatch input (tests/workflow_action_pins_contract.py); the
# remote spellings are kept so a job is still found if one returns.
REPRO_SETUP_ACTIONS = (
    "./.mga/setup-reprobuild",
    "./.mga/setup-dev-env",
    "metacraft-labs/metacraft-github-actions/setup-reprobuild@",
    "metacraft-labs/metacraft-github-actions/setup-dev-env@",
)
ROOT_EXPORT = re.compile(r"\"REPROBUILD_REPO_ROOT=[^\"]+\"[^\n]*\$env:GITHUB_ENV")


class ContractError(Exception):
    """A workflow violates the contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def load(name: str, text: str) -> dict[str, Any]:
    document = yaml.safe_load(text)
    require(isinstance(document, dict), f"{name}: not a YAML mapping")
    return document


def check_env(where: str, env: Any) -> int:
    """Reject a `..` segment in any REPROBUILD_* entry; return entries seen."""

    if not isinstance(env, dict):
        # An `env:` given as one `${{ ... }}` expression has no literal values.
        return 0
    seen = 0
    for key, value in env.items():
        if not str(key).startswith(VARIABLE_PREFIX):
            continue
        seen += 1
        require(
            not DOTDOT_SEGMENT.search(str(value)),
            f"{where}: env {key}={value!r} has a `..` segment, which repro "
            "v0.2.10+ refuses; pass an absolute path",
        )
    return seen


def check_script(where: str, script: Any) -> int:
    """Reject a REPROBUILD_* assignment with a `..` segment in a run script."""

    seen = 0
    for name, value in SCRIPT_ASSIGNMENT.findall(str(script or "")):
        seen += 1
        require(
            not DOTDOT_SEGMENT.search(value),
            f"{where}: run script assigns {name}={value!r}, which has a `..` "
            "segment repro v0.2.10+ refuses; pass an absolute path",
        )
    return seen


def check_export_before_repro(where: str, steps: list[dict[str, Any]]) -> None:
    """Require a GITHUB_ENV export of REPROBUILD_REPO_ROOT before repro runs."""

    first_repro = next(
        (
            index
            for index, step in enumerate(steps)
            if str(step.get("uses", "")).startswith(REPRO_SETUP_ACTIONS)
        ),
        None,
    )
    require(first_repro is not None, f"{where}: no repro setup action found")
    require(
        any(ROOT_EXPORT.search(str(step.get("run", ""))) for step in steps[:first_repro]),
        f"{where}: REPROBUILD_REPO_ROOT must be exported through GITHUB_ENV in a "
        "step before the first repro setup action",
    )


def validate(workflows: dict[str, str]) -> int:
    """Validate every workflow; return the number of REPROBUILD_* values seen."""

    seen = 0
    jobs_by_key: dict[tuple[str, str], dict[str, Any]] = {}
    for name, text in workflows.items():
        document = load(name, text)
        seen += check_env(f"{name}: workflow", document.get("env"))
        for job_id, job in (document.get("jobs") or {}).items():
            if not isinstance(job, dict):
                continue
            jobs_by_key[(name, job_id)] = job
            seen += check_env(f"{name}: {job_id}", job.get("env"))
            for index, step in enumerate(job.get("steps") or []):
                label = f"{name}: {job_id}: step {index} ({step.get('name', step.get('uses', 'run'))})"
                seen += check_env(label, step.get("env"))
                seen += check_script(label, step.get("run"))
    for key in EXPORT_BEFORE_REPRO_JOBS:
        where = f"{key[0]}: {key[1]}"
        require(key in jobs_by_key, f"{where}: job not found (stale EXPORT_BEFORE_REPRO_JOBS entry?)")
        check_export_before_repro(where, jobs_by_key[key].get("steps") or [])
    require(seen > 0, "no REPROBUILD_* value found in any workflow; the scan is broken")
    return seen


def mutation_suite(workflows: dict[str, str]) -> int:
    """Prove the contract rejects each regression it exists to catch."""

    release = workflows["release.yml"]
    job_env_anchor = "      CARGO_PROFILE_RELEASE_CODEGEN_UNITS: 16\n\n    steps:\n"
    export_step_start = "      - name: Export the reprobuild sibling path\n"
    export_line = (
        '          "REPROBUILD_REPO_ROOT=$reproRoot" | Out-File -FilePath '
        "$env:GITHUB_ENV -Append -Encoding utf8\n"
    )
    repro_step = "      - name: Install the pinned repro CLI\n"

    def mutate(old: str, new: str) -> dict[str, str]:
        require(old in release, f"mutation source missing in release.yml: {old!r}")
        return {**workflows, "release.yml": release.replace(old, new, 1)}

    def without_export_step() -> dict[str, str]:
        start = release.index(export_step_start)
        end = release.index(repro_step, start)
        # Keep the comment block above the step; drop only the step itself.
        return {**workflows, "release.yml": release[:start] + release[end:]}

    def export_step_after_repro() -> dict[str, str]:
        start = release.index(export_step_start)
        end = release.index(repro_step, start)
        step = release[start:end]
        rest = release[:start] + release[end:]
        insert = rest.index("      - name: Ensure sibling repos are junctioned", start)
        return {**workflows, "release.yml": rest[:insert] + step + rest[insert:]}

    mutations = {
        "job-env-dotdot-restored": mutate(
            job_env_anchor,
            "      CARGO_PROFILE_RELEASE_CODEGEN_UNITS: 16\n"
            "      REPROBUILD_REPO_ROOT: ${{ github.workspace }}/../reprobuild\n\n"
            "    steps:\n",
        ),
        "job-env-backslash-dotdot": mutate(
            job_env_anchor,
            "      CARGO_PROFILE_RELEASE_CODEGEN_UNITS: 16\n"
            "      REPROBUILD_SOURCE_ROOT: ${{ github.workspace }}\\..\\reprobuild\n\n"
            "    steps:\n",
        ),
        "step-env-dotdot": mutate(
            repro_step,
            repro_step
            + "        env:\n"
            + "          REPROBUILD_REPO_ROOT: ${{ github.workspace }}/../reprobuild\n",
        ),
        "github-env-write-dotdot": mutate(
            export_line,
            '          "REPROBUILD_REPO_ROOT=$env:GITHUB_WORKSPACE/../reprobuild" '
            "| Out-File -FilePath $env:GITHUB_ENV -Append -Encoding utf8\n",
        ),
        "export-step-removed": without_export_step(),
        "export-step-after-repro-setup": export_step_after_repro(),
    }
    for label, mutated in mutations.items():
        try:
            validate(mutated)
        except ContractError:
            continue
        raise ContractError(f"mutation {label!r} was accepted")
    return len(mutations)


def main() -> int:
    workflows = {
        path.name: path.read_text(encoding="utf-8")
        for path in sorted(WORKFLOW_DIR.glob("*.yml"))
    }
    seen = validate(workflows)
    rejected = mutation_suite(workflows)
    print(
        f"{seen} REPROBUILD_* values carry no `..` segment; "
        f"{len(EXPORT_BEFORE_REPRO_JOBS)} job(s) export REPROBUILD_REPO_ROOT before repro; "
        f"{rejected} negative mutations rejected"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        sys.exit(1)
