#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The mutation harness of tests/agents_branch_ci_contract.py proves nothing
with a mutation that breaks a workflow's syntax: the contract never reads the
change it was written to reject. So every mutation of a workflow leaves valid
YAML, and a mutation that would not is reported as an error of the harness,
naming the mutation and the file, instead of a parser traceback.

Run by tests/agents-branch-ci-contract-test before the harness itself.
"""

from __future__ import annotations

from pathlib import Path
import shutil
import sys
import tempfile

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agents_branch_ci_contract_mutations as mutations  # noqa: E402


def fresh_copy(scratch: Path, relative: str) -> Path:
    tree = Path(tempfile.mkdtemp(dir=scratch))
    target = tree / relative
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(mutations.ROOT / relative, target)
    return tree


def every_workflow_mutation_leaves_valid_yaml(scratch: Path) -> list[str]:
    failures = []
    workflow_mutations = [
        name for name, (relative, _, _) in mutations.MUTATIONS.items() if relative.endswith((".yml", ".yaml"))
    ]
    if len(workflow_mutations) < 10:
        failures.append(f"vacuity: only {len(workflow_mutations)} workflow mutations found")
    for name in workflow_mutations:
        relative = mutations.MUTATIONS[name][0]
        tree = fresh_copy(scratch, relative)
        try:
            mutations.mutate(tree, name)
            yaml.load((tree / relative).read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
        except (SystemExit, Exception) as error:  # noqa: BLE001 - each is a finding
            failures.append(f"{name}: {type(error).__name__}: {str(error).splitlines()[0] if str(error) else ''}")
    return failures


def an_unparsable_mutation_is_a_harness_error(scratch: Path) -> list[str]:
    name = "harness-test-breaks-the-syntax"
    relative = mutations.CI
    mutations.MUTATIONS[name] = (relative, "name: CI\n", "name: CI\n  stray: [\n")
    try:
        tree = fresh_copy(scratch, relative)
        try:
            mutations.mutate(tree, name)
        except SystemExit as error:
            message = str(error)
            if "harness error" in message and name in message and relative in message:
                return []
            return [f"the harness stopped without naming the harness, the mutation and the file: {message!r}"]
        except Exception as error:  # noqa: BLE001
            return [f"the harness raised {type(error).__name__} instead of a harness error: {error}"]
        return ["the harness wrote an unparsable workflow and went on"]
    finally:
        del mutations.MUTATIONS[name]


def main() -> None:
    scratch = Path(tempfile.mkdtemp(prefix="agents-branch-ci-harness."))
    try:
        failures = []
        for check in (every_workflow_mutation_leaves_valid_yaml, an_unparsable_mutation_is_a_harness_error):
            found = check(scratch)
            print(f"{'FAIL' if found else 'ok'} {check.__name__}")
            failures += [f"{check.__name__}: {failure}" for failure in found]
        if failures:
            raise SystemExit("\n".join(failures))
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    main()
