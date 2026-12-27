#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Keep integration tests out of the --lib coverage hole in required Unix CI.

Parse Actions YAML and Just's own recipe AST, then execute the real matrix
generator and aggregate decision for successful, failed, cancelled and skipped
shards. No Cargo build, network service or mutable baseline is needed here.

The test, lint and test-matrix jobs carry exactly the same-repository
condition (they run for a pull request only when the pull request's branch is
in this repository), and the Rust tests aggregate exactly that condition
joined to `always()`; a missing or any other condition is refused.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

import yaml


ROOT = Path(__file__).resolve().parents[1]
PACKAGE_STEP = "Run complete Extras package tests"
CONTRACT_STEP = "Verify complete Extras CI coverage"
PACKAGE_RUN = "just test-rust-package-focused ah-extensions --locked --retries 0"
CONTRACT_RUN = "just test-extras-ci-coverage-contract"
# The one condition the coverage jobs carry, compared character for character with their `if:` as BaseLoader reads
# it; the aggregate joins it to `always()` in this exact form.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
)
GATE_IF = f"({SAME_REPOSITORY}) && (always())"


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


# The `just` attributes that can stop a recipe existing on a platform. Nothing
# else an attribute does is this contract's business, so the platform ones are
# named and the rest ignored: a counted or exact-list check turns an added
# `[doc(...)]` into a red required gate, which is how `lint` failed on
# 2026-10-29.
PLATFORM_ATTRIBUTES = frozenset({"linux", "macos", "openbsd", "unix", "windows"})


def attribute_names(recipe: dict) -> set[str]:
    """The names of a dumped recipe's attributes.

    `just --dump --dump-format json` prints a valueless attribute as a string
    (`"positional-arguments"`) and a parameterised one as a single-key object
    (`{"doc": "..."}`, `{"group": "..."}`).
    """
    names: set[str] = set()
    for attribute in recipe["attributes"]:
        names.update(attribute.keys() if isinstance(attribute, dict) else {attribute})
    return names


def mandatory(node: dict, name: str, condition: str | None = None) -> None:
    """No `if:` on `node`; with `condition`, an `if:` equal to it, character for character, is required."""
    if condition is None:
        require("if" not in node, f"{name}: cannot conditionally skip coverage")
    else:
        require(
            node.get("if") == condition,
            f"{name}: cannot conditionally skip coverage; the only condition allowed is exactly {condition!r}",
        )
    require("continue-on-error" not in node, f"{name}: cannot mask failure")


def step(job: dict, name: str) -> dict:
    matches = [item for item in job["steps"] if item.get("name") == name]
    require(len(matches) == 1, f"expected exactly one {name!r} step")
    return matches[0]


def run_shell(script: str, **env: str) -> subprocess.CompletedProcess:
    result = subprocess.run(
        ["bash", "--noprofile", "--norc", "-e", "-o", "pipefail", "-c", script],
        cwd=ROOT,
        env={**os.environ, "BASH_ENV": "", **env},
        text=True,
        encoding="utf-8",
        capture_output=True,
        timeout=30,
    )
    print(f"shell exit={result.returncode}\n{result.stdout}{result.stderr}")
    return result


def recipe_body(recipe: dict) -> str:
    """Render the two recipes' limited interpolation forms from Just's AST."""
    lines = []
    for line in recipe["body"]:
        parts = []
        for item in line:
            if isinstance(item, str):
                parts.append(item)
            elif item == [["call", "just_executable"]]:
                parts.append("{{just_executable()}}")
            else:
                require(
                    len(item) == 1 and len(item[0]) == 2 and item[0][0] == "variable",
                    "focused recipe must retain literal argv and variable substitutions",
                )
                parts.append("{{" + item[0][1] + "}}")
        lines.append("".join(parts))
    return "\n".join(lines)


def main(just: str) -> None:
    # BaseLoader preserves GitHub's `on` key (YAML 1.1 otherwise coerces it).
    workflow = yaml.load(
        (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"),
        Loader=yaml.BaseLoader,
    )
    jobs = workflow["jobs"]
    for trigger in ("pull_request", "merge_group"):
        require(trigger in workflow["on"], f"required {trigger} workflow trigger missing")
    require("paths" not in workflow["on"]["pull_request"], "cannot path-filter this gate")
    require("paths-ignore" not in workflow["on"]["pull_request"], "cannot path-exclude this gate")
    test = jobs["test"]
    require(
        test.get("if") == SAME_REPOSITORY,
        f"required Unix test job cannot conditionally skip; the only condition allowed is exactly {SAME_REPOSITORY!r}",
    )
    require(test["needs"] == ["test-matrix"], "Unix job must consume test matrix")
    require(test["strategy"]["matrix"] == "${{ fromJson(needs.test-matrix.outputs.matrix) }}", "Unix matrix wiring changed")
    require(test["runs-on"] == "${{ matrix.runner }}", "Unix runner must come from matrix")
    require(test.get("continue-on-error") == "${{ matrix.allowedToFail }}", "Unix job must honor matrix failure policy")
    extras = step(test, PACKAGE_STEP)
    require(extras == {"name": PACKAGE_STEP, "run": PACKAGE_RUN}, "complete Extras command must be unfiltered, unconditional and failure-propagating")
    broad = [index for index, item in enumerate(test["steps"]) if "test-rust-unit-shard" in item.get("run", "")]
    require(len(broad) == 1 and test["steps"].index(extras) < broad[0], "complete package must run before broad --lib shard")

    lint = jobs["lint"]
    mandatory(lint, "lint", SAME_REPOSITORY)
    require(step(lint, CONTRACT_STEP) == {"name": CONTRACT_STEP, "run": CONTRACT_RUN}, "lint must execute the unmasked coverage contract")
    require(lint["steps"].index(step(lint, CONTRACT_STEP)) < lint["steps"].index(step(lint, "Run Lint")), "contract must precede broader lint")

    matrix_job = jobs["test-matrix"]
    mandatory(matrix_job, "test-matrix", SAME_REPOSITORY)
    generators = [item for item in matrix_job["steps"] if item.get("id") == "generate"]
    require(len(generators) == 1, "exactly one matrix generator required")
    mandatory(generators[0], "matrix generator")
    require(matrix_job["outputs"]["matrix"] == "${{ steps.generate.outputs.matrix }}", "matrix output must bind to generator")
    with tempfile.TemporaryDirectory(prefix="ah-extras-ci-matrix-") as scratch:
        output = Path(scratch) / "outputs"
        require(run_shell(generators[0]["run"], GITHUB_OUTPUT=output.as_posix()).returncode == 0, "real matrix generator failed")
        values = [line.removeprefix("matrix=") for line in output.read_text().splitlines() if line.startswith("matrix=")]
        require(len(values) == 1, "generator must emit exactly one matrix")
        matrix = json.loads(values[0])["include"]
    require({item["name"] for item in matrix} == {"x86_64-linux", "aarch64-darwin"}, "both Unix platforms must run")
    require(all(item["allowedToFail"] is False for item in matrix), "Unix package coverage must not be allowed to fail")

    parsed = subprocess.run(
        [just, "--justfile", str(ROOT / "Justfile"), "--dump", "--dump-format", "json"],
        check=True, text=True, encoding="utf-8", capture_output=True, timeout=30,
    )
    recipes = json.loads(parsed.stdout)["recipes"]
    focused = recipes["test-rust-package-focused"]
    # `[positional-arguments]` forwards `*args` intact (see `quote-args` in the
    # Justfile); a platform attribute could drop the recipe somewhere.
    focused_attributes = attribute_names(focused)
    require("positional-arguments" in focused_attributes, "focused recipe must forward *args intact")
    require(
        not focused_attributes & PLATFORM_ATTRIBUTES,
        "focused recipe cannot be platform-conditional",
    )
    expected = (
        '"{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- '
        '"{{root-dir}}/scripts/rust-test-binary-env.sh" bash -c '
        "'CI_SKIP_TRACKER_WORKSPACE_ROOT=\"{{root-dir}}\" {{CARGO_DEBUG_ENV}} "
        "cargo nextest run -p {{pkg}} --profile single'\"$(shift; {{quote-args}})\""
    )
    require(recipe_body(focused) == expected, "focused recipe must execute the full package via existing guarded nextest wrappers")
    contract = recipes["test-extras-ci-coverage-contract"]
    require(
        not attribute_names(contract) & PLATFORM_ATTRIBUTES,
        "contract recipe cannot be platform-conditional",
    )
    require(
        recipe_body(contract) == '@bash "{{root-dir}}/tests/extensions-ci-coverage-contract-test" "{{just_executable()}}"',
        "contract recipe must invoke its real checker without masking",
    )
    wrapper = (ROOT / "tests/extensions-ci-coverage-contract-test").read_text(encoding="utf-8")
    require(
        'if ! python3 "${root}/tests/extensions_ci_coverage_contract.py" "$1" >"$log_file" 2>&1; then' in wrapper
        and "  exit 1\nfi" in wrapper,
        "contract wrapper must execute the Python checker and propagate failure",
    )

    aggregate = jobs["rust-tests"]
    require(aggregate.get("name") == "Rust tests", "preserve required branch-protection check name")
    require(
        aggregate.get("if") == GATE_IF,
        f"aggregate must inspect failed and skipped dependencies: its condition is exactly {GATE_IF!r}",
    )
    require("continue-on-error" not in aggregate, "aggregate cannot mask failures")
    # `sandbox-isolation` (AH4) runs the Linux sandbox isolation suites on an
    # ephemeral guest; it is folded into this required aggregate so a sandbox
    # escape blocks the merge like any other Rust failure.
    needs = ("test", "commercial-platform-pg", "sandbox-isolation")
    require(set(aggregate["needs"]) == set(needs), "aggregate must depend on both Rust workspaces and the sandbox isolation job")
    aggregate_step = step(aggregate, "Check shard results")
    mandatory(aggregate_step, "aggregate decision")
    outcomes = [("success",) * len(needs)] + [
        tuple(failure if i == j else "success" for i in range(len(needs)))
        for failure in ("failure", "cancelled", "skipped")
        for j in range(len(needs))
    ]
    # Every leg must actually have run and passed, on every event ci.yml runs
    # on (no CI runs on pushes to `agents`; tests/agents_branch_ci_contract.py).
    # `github.event_name` is still substituted, so an aggregate that starts to
    # branch on the event is judged on what it decides, not rejected for
    # mentioning it.
    def aggregate_passes(by_need: dict[str, str], _event: str) -> bool:
        return all(value == "success" for value in by_need.values())

    events = ("pull_request", "merge_group", "workflow_dispatch")
    checked = 0
    for event in events:
        for results in outcomes:
            script = aggregate_step["run"]
            for need, value in zip(needs, results):
                script = script.replace(f"${{{{ needs.{need}.result }}}}", value)
            script = script.replace("${{ github.event_name }}", event)
            require("${{" not in script, "aggregate reads a dependency this contract does not simulate")
            result = run_shell(script)
            expected = aggregate_passes(dict(zip(needs, results)), event)
            require(
                (result.returncode == 0) == expected,
                f"aggregate on {event} got {'/'.join(results)} wrong",
            )
            checked += 1
    print(f"parsed workflow and Just coverage checks passed; real Unix matrix and {checked} aggregate outcomes verified")


if __name__ == "__main__":
    main(sys.argv[1])
