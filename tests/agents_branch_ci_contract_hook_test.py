#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The agents-branch CI contract runs in the local gates.

CI never runs on `agents`, so a workflow change that puts CI back on it is
caught only by the local gates (branching-policy.md, "`agents` Has No CI:
Local Gates Only"). This test reads .pre-commit-config.yaml as pre-commit
does and requires a hook that:

* runs `just test-agents-branch-ci-contract`, whose recipe runs the contract
  and its mutation harness;
* fires, under pre-commit's own selection (the `files` and `exclude` regexes
  searched against the path, `types` defaulting to `file`), on a change to
  any workflow, anything under .github/, and the files the contract reads;
* runs at pre-commit and at pre-push, and is not skipped by `pass_filenames`
  selection or a manual-only stage.

A control path outside that set must not fire it, so the selection is not
vacuously "every file".
"""

from __future__ import annotations

from pathlib import Path
import re
import sys

import yaml

ROOT = Path(__file__).resolve().parents[1]
RECIPE = "test-agents-branch-ci-contract"
MUST_FIRE = (
    ".github/workflows/hub-hot-paths.yml",
    ".github/workflows/ci.yml",
    ".github/workflows/a-new-workflow.yaml",
    ".github/actions/some-action/action.yml",
    "tests/agents_branch_ci_contract.py",
    "tests/agents_branch_ci_contract_mutations.py",
    "tests/agents-branch-ci-contract-test",
    "Justfile",
    "scripts/in-delegated-cgroup.sh",
    "scripts/check-sandbox-isolation-prereqs.sh",
    "docs/Sandbox-Isolation-Testing.md",
)
MUST_NOT_FIRE = ("crates/ah-rest-server/src/lib.rs", "README.md")


def hooks() -> tuple[list[dict], dict]:
    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
    return [hook for repo in config.get("repos", []) for hook in repo.get("hooks", [])], config


def fires(hook: dict, path: str) -> bool:
    if not re.search(hook.get("files", ""), path):
        return False
    exclude = hook.get("exclude")
    if exclude and re.search(exclude, path):
        return False
    return set(hook.get("types", ["file"])) <= {"file", "text"}


def main() -> None:
    all_hooks, config = hooks()
    failures = []
    gates = [hook for hook in all_hooks if hook.get("entry", "").split()[:2] == ["just", RECIPE]]
    if len(gates) != 1:
        raise SystemExit(f"expected one hook whose entry is `just {RECIPE}`, found {len(gates)}")
    gate = gates[0]
    stages = set(gate.get("stages", config.get("default_stages", ["pre-commit"])))
    for stage in ("pre-commit", "pre-push"):
        if stage not in stages:
            failures.append(f"{gate['id']}: does not run at {stage} (stages {sorted(stages)})")
    if gate.get("pass_filenames", True) is not False:
        failures.append(f"{gate['id']}: must check the whole tree (pass_filenames: false)")
    for path in MUST_FIRE:
        if not fires(gate, path):
            failures.append(f"{gate['id']}: does not fire on a change to {path}")
    for path in MUST_NOT_FIRE:
        if fires(gate, path):
            failures.append(f"{gate['id']}: fires on unrelated {path} (selection is vacuous)")
    justfile = (ROOT / "Justfile").read_text(encoding="utf-8")
    if not re.search(rf"^{re.escape(RECIPE)}:\n(?:[ \t]+.*\n)*?[ \t]+.*tests/agents-branch-ci-contract-test", justfile, re.M):
        failures.append(f"Justfile: recipe {RECIPE} does not run tests/agents-branch-ci-contract-test")
    runner = (ROOT / "tests/agents-branch-ci-contract-test").read_text(encoding="utf-8")
    for script in ("agents_branch_ci_contract.py", "agents_branch_ci_contract_mutations.py"):
        if script not in runner:
            failures.append(f"tests/agents-branch-ci-contract-test does not run {script}")
    if failures:
        raise SystemExit("\n".join(failures))
    print(f"ok: {gate['id']} runs the agents-branch CI contract at pre-commit and pre-push on {len(MUST_FIRE)} paths")


if __name__ == "__main__":
    main()
