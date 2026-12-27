#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Fail-closed source and runtime contract for Cargo policy failure evidence.

The real Cargo registry policy remains the required, executable CI gate. This
fast oracle only protects its failure log's run-attempt isolation and upload
controls; it neither retries nor waives the fixed-output/offline verification.
"""

from __future__ import annotations

import inspect
import os
import subprocess
import sys
import tempfile
from pathlib import Path

import yaml

from cargo_registry_contract import main as cargo_registry_policy_main
from cargo_registry_fod_contract import validate_protected_wiring
from nix_flake_output_contract import (
    ContractError,
    indentation,
    job_block,
    read,
    require,
    step_block,
    step_property_lines,
)


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github/workflows/ci.yml"
JUSTFILE = ROOT / "Justfile"
GATE_WRAPPER = ROOT / "tests/cargo-registry-contract-test"
SOURCE_WRAPPER = ROOT / "tests/cargo-registry-failure-artifact-contract-test"
COLD_WRAPPER = ROOT / "tests/cargo-registry-fod-contract-test"
SOURCE = "ci.yml/lint Cargo registry failure artifact"
FAST_NAME = "Verify Cargo registry failure artifact contract"
COLD_NAME = "Verify Cargo registry FOD cold-start protocol"
GATE_NAME = "Verify Cargo registry policy"
ARTIFACT_NAME = "Upload failed Cargo registry contract log"
LOG_DIR = "${{ runner.temp }}/cargo-registry-contract-${{ github.run_id }}-${{ github.run_attempt }}"
LOG_GLOB = LOG_DIR + "/cargo-registry-contract.*.log"
CONDITION = "${{ failure() && steps.cargo_registry_contract.conclusion == 'failure' }}"
ARTIFACT_INPUTS = {
    "name": "cargo-registry-failure-${{ github.run_id }}-${{ github.run_attempt }}",
    "path": LOG_GLOB,
    "if-no-files-found": "error",
}

# Compare the whole executable wrapper, not one reassuring substring. The
# reviewed required gate writes exactly one unique log and exits nonzero on
# policy failure; a shell retry, success mask, or direct persistent log fails.
EXPECTED_GATE_WRAPPER = [
    "set -euo pipefail",
    'root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"',
    'log_dir="${AH_TEST_LOG_DIR:-${root}/.result/test-logs}"',
    'mkdir -p "$log_dir"',
    'log_file="$(mktemp "${log_dir}/cargo-registry-contract.XXXXXX.log")"',
    "fail() {",
    "printf 'Cargo registry contract regression failed; log: %s (%s bytes)\\n' \\",
    '"$log_file" "$(wc -c <"$log_file")" >&2',
    "exit 1",
    "}",
    'python3 "${root}/tests/cargo_registry_contract.py" >"$log_file" 2>&1 || fail',
    "printf 'ok: Rust packages fetch crates.io archives from the static registry CDN\\n'",
]
EXPECTED_SOURCE_WRAPPER = [
    "set -euo pipefail",
    'root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"',
    'log_dir="${AH_TEST_LOG_DIR:-${root}/.result/test-logs}"',
    'mkdir -p "$log_dir"',
    'log_file="$(mktemp "${log_dir}/cargo-registry-failure-artifact-contract.XXXXXX.log")"',
    "fail() {",
    "printf 'Cargo registry failure artifact contract failed; log: %s (%s bytes)\\n' "
    '"$log_file" "$(wc -c <"$log_file")" >&2',
    "exit 1",
    "}",
    'python3 "${root}/tests/cargo_registry_failure_artifact_contract.py" >"$log_file" 2>&1 || fail',
    "printf 'ok: required Cargo registry gate publishes only its current unique failure log\\n'",
]


def active_lines(script: str) -> list[str]:
    """Ignore documentation but never ignore an executable shell control."""

    return [
        line.strip()
        for line in script.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]


def validate_wrappers(gate_wrapper: str, source_wrapper: str) -> None:
    require(
        active_lines(gate_wrapper) == EXPECTED_GATE_WRAPPER,
        "required Cargo registry wrapper must keep the unique log and nonzero policy failure",
    )
    require(
        active_lines(source_wrapper) == EXPECTED_SOURCE_WRAPPER,
        "fast Cargo registry artifact wrapper must execute its source oracle with a unique log",
    )


def validate_justfile(justfile: str) -> None:
    lines = justfile.splitlines()
    for recipe, wrapper in (
        ("test-cargo-registry-failure-artifact-contract", "cargo-registry-failure-artifact-contract-test"),
        ("test-cargo-registry-contract", "cargo-registry-contract-test"),
    ):
        required_command = f'    @"{{{{root-dir}}}}/tests/{wrapper}"'
        starts = [index for index, line in enumerate(lines) if line == f"{recipe}:"]
        require(len(starts) == 1, f"Justfile must expose exactly one executable {recipe} recipe")
        end = starts[0] + 1
        while end < len(lines) and (not lines[end].strip() or indentation(lines[end]) > 0):
            end += 1
        active_body = [
            line.rstrip()
            for line in lines[starts[0] + 1 : end]
            if line.strip() and not line.lstrip().startswith("#")
        ]
        require(
            active_body == [required_command],
            f"Justfile must expose exactly one executable {recipe} recipe",
        )


# The one condition the required lint job carries, compared character for character with its `if:`.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
)
LINT_CONDITION_REFUSAL = f"{SOURCE}: required lint job must carry exactly the same-repository condition"


def validate_workflow(workflow: str) -> None:
    """Check both raw keys and effective YAML, so duplicate keys cannot win."""

    try:
        document = yaml.safe_load(workflow)
    except yaml.YAMLError as error:
        raise ContractError(f"{SOURCE}: invalid YAML: {error}") from error
    require(isinstance(document, dict), f"{SOURCE}: workflow must be a mapping")
    jobs = document.get("jobs")
    require(isinstance(jobs, dict), f"{SOURCE}: jobs must be a mapping")
    parsed_job = jobs.get("lint")
    # The gate must stay on a self-hosted Linux x64 runner; which class of
    # self-hosted runner serves it is a capacity decision, so extra labels
    # are allowed. `lint` carries `bare-metal` because it substitutes the
    # devshell and builds the workspace, which needs a warm CARGO_TARGET_DIR.
    # The `wrong-lint-runner` mutation below still proves a move to a
    # GitHub-hosted runner is rejected.
    parsed_labels = parsed_job.get("runs-on") if isinstance(parsed_job, dict) else None
    require(
        isinstance(parsed_job, dict)
        and "continue-on-error" not in parsed_job
        and isinstance(parsed_labels, list)
        and {"self-hosted", "linux", "x64"}.issubset(set(parsed_labels)),
        f"{SOURCE}: required lint job cannot be disabled or failure-masked",
    )
    # The lint job carries exactly the same-repository condition (it runs for a pull request only when the pull
    # request's branch is in this repository); a missing or any other condition is refused.
    require(
        parsed_job.get("if") == SAME_REPOSITORY,
        f"{LINT_CONDITION_REFUSAL}, found {parsed_job.get('if')!r}",
    )
    steps = parsed_job.get("steps")
    require(isinstance(steps, list), f"{SOURCE}: required lint steps must remain a list")
    job = job_block(workflow, "lint", "ci.yml")
    blocks = {
        name: step_block(job, name, SOURCE)
        for name in (COLD_NAME, FAST_NAME, GATE_NAME, ARTIFACT_NAME)
    }
    parsed: dict[str, dict] = {}
    for name in blocks:
        matches = [step for step in steps if isinstance(step, dict) and step.get("name") == name]
        require(len(matches) == 1, f"{SOURCE}: expected one effective {name} step")
        parsed[name] = matches[0]
    cold, fast, gate, artifact = (
        parsed[name] for name in (COLD_NAME, FAST_NAME, GATE_NAME, ARTIFACT_NAME)
    )
    require(
        steps.index(cold) + 1 == steps.index(fast)
        and steps.index(fast) + 1 == steps.index(gate)
        and steps.index(gate) + 1 == steps.index(artifact)
        and job.index(blocks[COLD_NAME]) < job.index(blocks[FAST_NAME])
        < job.index(blocks[GATE_NAME]) < job.index(blocks[ARTIFACT_NAME]),
        f"{SOURCE}: cold oracle must precede the adjacent fast artifact, policy, and upload steps",
    )
    require(
        set(cold) == {"name", "run"}
        and cold["run"] == "just test-cargo-registry-fod-contract"
        and step_property_lines(blocks[COLD_NAME], "run")
        == ["run: just test-cargo-registry-fod-contract"]
        and step_property_lines(blocks[COLD_NAME], "uses") == []
        and step_property_lines(blocks[COLD_NAME], "if") == []
        and step_property_lines(blocks[COLD_NAME], "continue-on-error") == [],
        f"{SOURCE}: the independent cold-start oracle must execute unconditionally",
    )
    require(
        set(fast) == {"name", "run"}
        and fast["run"] == "just test-cargo-registry-failure-artifact-contract"
        and step_property_lines(blocks[FAST_NAME], "run")
        == ["run: just test-cargo-registry-failure-artifact-contract"]
        and step_property_lines(blocks[FAST_NAME], "uses") == []
        and step_property_lines(blocks[FAST_NAME], "if") == []
        and step_property_lines(blocks[FAST_NAME], "continue-on-error") == [],
        f"{SOURCE}: fast source oracle must execute unconditionally and propagate failure",
    )
    require(
        set(gate) == {"name", "id", "env", "run"}
        and gate["id"] == "cargo_registry_contract"
        and gate["run"] == "just test-cargo-registry-contract"
        and gate["env"] == {"AH_TEST_LOG_DIR": LOG_DIR}
        and step_property_lines(blocks[GATE_NAME], "id") == ["id: cargo_registry_contract"]
        and step_property_lines(blocks[GATE_NAME], "env") == ["env:"]
        and step_property_lines(blocks[GATE_NAME], "run") == ["run: just test-cargo-registry-contract"]
        and step_property_lines(blocks[GATE_NAME], "uses") == []
        and step_property_lines(blocks[GATE_NAME], "if") == []
        and step_property_lines(blocks[GATE_NAME], "continue-on-error") == []
        and [
            line.strip()
            for line in blocks[GATE_NAME].splitlines()
            if indentation(line) == 10 and line.strip() and not line.lstrip().startswith("#")
        ] == [f"AH_TEST_LOG_DIR: {LOG_DIR}"],
        f"{SOURCE}: exact mandatory gate, id, and current run-attempt log dir must remain fail-closed",
    )
    expected_artifact = {"name", "if", "uses", "env", "with"}
    require(
        set(artifact) == expected_artifact
        and artifact["if"] == CONDITION
        and artifact["uses"] == "actions/upload-artifact@v4"
        and artifact["env"] == {"LD_LIBRARY_PATH": ""}
        and artifact["with"] == ARTIFACT_INPUTS
        and step_property_lines(blocks[ARTIFACT_NAME], "if") == [f"if: {CONDITION}"]
        and step_property_lines(blocks[ARTIFACT_NAME], "uses") == ["uses: actions/upload-artifact@v4"]
        and step_property_lines(blocks[ARTIFACT_NAME], "env") == ["env:"]
        and step_property_lines(blocks[ARTIFACT_NAME], "with") == ["with:"]
        and step_property_lines(blocks[ARTIFACT_NAME], "run") == []
        and [
            line.strip().partition(":")[0]
            for line in blocks[ARTIFACT_NAME].splitlines()
            if indentation(line) == 10 and line.strip() and not line.lstrip().startswith("#")
        ] == ["LD_LIBRARY_PATH", "name", "path", "if-no-files-found"]
        and "submodule-token.outputs.token" not in blocks[ARTIFACT_NAME]
        and "NIX_CONFIG" not in blocks[ARTIFACT_NAME]
        and "secrets." not in blocks[ARTIFACT_NAME],
        f"{SOURCE}: upload must select only this failed gate's exact complete log without credentials",
    )
    require(
        job.count("run: just test-cargo-registry-fod-contract") == 1
        and job.count("run: just test-cargo-registry-failure-artifact-contract") == 1
        and job.count("run: just test-cargo-registry-contract") == 1
        and job.count("id: cargo_registry_contract") == 1
        and job.count("AH_TEST_LOG_DIR:") == 2
        and job.count(f"AH_TEST_LOG_DIR: {LOG_DIR}") == 1
        and job.count(f"path: {LOG_GLOB}") == 1
        and job.count("uses: actions/upload-artifact@v4") == 2
        and job.count("${{ runner.temp }}") == 4
        and job.count("${{ github.run_id }}") == 6
        and job.count("${{ github.run_attempt }}") == 6,
        f"{SOURCE}: no duplicate or broad log/action identity may escape the two required gates",
    )


def validate_sources(
    workflow: str, justfile: str, gate_wrapper: str, source_wrapper: str
) -> None:
    validate_workflow(workflow)
    validate_protected_wiring(
        workflow,
        justfile,
        read(COLD_WRAPPER),
        inspect.getsource(cargo_registry_policy_main),
    )
    validate_justfile(justfile)
    validate_wrappers(gate_wrapper, source_wrapper)


def replace_once(original: str, old: str, new: str, label: str) -> str:
    require(original.count(old) == 1, f"{label}: fixture must occur exactly once")
    return original.replace(old, new, 1)


def runs_on_line(job: str, label: str) -> str:
    """The job's own `runs-on:` line, whatever labels it carries.

    A mutation that retargets the runner must not hard-code today's label
    set: the labels are a capacity decision and do change (`lint` gained
    `bare-metal`), and a fixture spelling them out silently stops matching,
    which makes `replace_once` fail the whole contract instead of testing it.
    """

    matches = [line for line in job.splitlines(keepends=True) if line.startswith("    runs-on:")]
    require(len(matches) == 1, f"{label}: lint job must declare exactly one runs-on")
    return matches[0]


def assert_mutations_rejected(
    workflow: str, justfile: str, gate_wrapper: str, source_wrapper: str
) -> int:
    """Hostile edits are valid YAML and target the exact protected component."""

    job = job_block(workflow, "lint", "ci.yml")
    cold = step_block(job, COLD_NAME, SOURCE)
    fast = step_block(job, FAST_NAME, SOURCE)
    gate = step_block(job, GATE_NAME, SOURCE)
    artifact = step_block(job, ARTIFACT_NAME, SOURCE)
    cases: list[tuple[str, str, str, str, str]] = []

    def mutate_step(label: str, block: str, old: str, new: str) -> None:
        changed = replace_once(block, old, new, label)
        changed_job = replace_once(job, block, changed, label)
        cases.append((label, replace_once(workflow, job, changed_job, label), justfile, gate_wrapper, source_wrapper))

    def mutate_job(label: str, changed: str) -> None:
        cases.append((label, replace_once(workflow, job, changed, label), justfile, gate_wrapper, source_wrapper))

    for label, block in (
        ("missing-cold", cold),
        ("missing-fast", fast),
        ("missing-gate", gate),
        ("missing-upload", artifact),
    ):
        mutate_job(label, replace_once(job, block, "", label))
    mutate_step(
        "cold-skipped",
        cold,
        "run: just test-cargo-registry-fod-contract",
        "if: false\n        run: just test-cargo-registry-fod-contract",
    )
    mutate_step(
        "cold-masked",
        cold,
        "run: just test-cargo-registry-fod-contract",
        "run: just test-cargo-registry-fod-contract || true",
    )
    mutate_step(
        "cold-disconnected",
        cold,
        "run: just test-cargo-registry-fod-contract",
        "run: true",
    )
    mutate_job("duplicate-cold", replace_once(job, cold, cold + cold, "duplicate-cold"))
    placeholder = "__HOSTILE_CARGO_ARTIFACT_REORDER__"
    mutate_job(
        "upload-before-gate",
        job.replace(gate, placeholder, 1).replace(artifact, gate, 1).replace(placeholder, artifact, 1),
    )
    placeholder = "__HOSTILE_CARGO_FAST_REORDER__"
    mutate_job(
        "fast-after-gate",
        job.replace(fast, placeholder, 1).replace(gate, fast, 1).replace(placeholder, gate, 1),
    )
    mutate_job("disabled-lint-job", replace_once(job, "    steps:\n", "    if: false\n    steps:\n", "disabled-lint-job"))
    lint_if = f"  lint:\n    if: {SAME_REPOSITORY}\n"
    mutate_job(
        "lint-condition-changed",
        replace_once(
            job,
            lint_if,
            "  lint:\n    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo.owner.login"
            " == github.repository_owner\n",
            "lint-condition-changed",
        ),
    )
    mutate_job("lint-condition-removed", replace_once(job, lint_if, "  lint:\n", "lint-condition-removed"))
    mutate_job(
        "lint-condition-extra-clause",
        replace_once(
            job, lint_if, f"  lint:\n    if: ({SAME_REPOSITORY}) && (github.run_attempt == '1')\n", "lint-condition-extra-clause"
        ),
    )
    mutate_job(
        "wrong-lint-runner",
        replace_once(job, runs_on_line(job, "wrong-lint-runner"), "    runs-on: ubuntu-latest\n", "wrong-lint-runner"),
    )
    mutate_job(
        "failure-masked-lint-job",
        replace_once(job, "    steps:\n", "    continue-on-error: true\n    steps:\n", "failure-masked-lint-job"),
    )
    mutate_job("duplicate-upload", replace_once(job, artifact, artifact + "\n" + artifact, "duplicate-upload"))
    mutate_job(
        "extra-upload",
        replace_once(job, artifact, artifact + "\n      - name: Broad diagnostic\n        uses: actions/upload-artifact@v4\n        with:\n          path: .result/\n", "extra-upload"),
    )
    mutate_job("interposed-step", replace_once(job, artifact, "      - name: Interposed\n        run: true\n\n" + artifact, "interposed-step"))
    mutate_step("fast-skipped", fast, "run: just test-cargo-registry-failure-artifact-contract", "if: false\n        run: just test-cargo-registry-failure-artifact-contract")
    mutate_step("fast-masked", fast, "run: just test-cargo-registry-failure-artifact-contract", "run: just test-cargo-registry-failure-artifact-contract || true")
    mutate_step("fast-disconnected", fast, "run: just test-cargo-registry-failure-artifact-contract", "run: true")
    mutate_step("gate-skipped", gate, "id: cargo_registry_contract", "if: false\n        id: cargo_registry_contract")
    mutate_step("gate-masked", gate, "run: just test-cargo-registry-contract", "run: just test-cargo-registry-contract || true")
    mutate_step("gate-continue-on-error", gate, "id: cargo_registry_contract", "id: cargo_registry_contract\n        continue-on-error: true")
    mutate_step("gate-id-removed", gate, "        id: cargo_registry_contract\n", "")
    mutate_step("gate-id-renamed", gate, "id: cargo_registry_contract", "id: different_gate")
    mutate_step("gate-log-dir-missing", gate, f"          AH_TEST_LOG_DIR: {LOG_DIR}\n", "")
    for label, replacement in (
        ("gate-persistent-log-dir", "${{ github.workspace }}/.result/test-logs"),
        ("gate-broad-runner-temp", "${{ runner.temp }}"),
        ("gate-no-run-id", "${{ runner.temp }}/cargo-registry-contract-${{ github.run_attempt }}"),
        ("gate-no-attempt", "${{ runner.temp }}/cargo-registry-contract-${{ github.run_id }}"),
        ("gate-sibling-attempt", LOG_DIR + "-prior"),
    ):
        mutate_step(label, gate, f"AH_TEST_LOG_DIR: {LOG_DIR}", f"AH_TEST_LOG_DIR: {replacement}")
    mutate_step("gate-duplicate-log-dir", gate, f"AH_TEST_LOG_DIR: {LOG_DIR}", f"AH_TEST_LOG_DIR: {LOG_DIR}\n          AH_TEST_LOG_DIR: {LOG_DIR}")
    mutate_step("upload-condition-missing", artifact, f"        if: {CONDITION}\n", "")
    for label, replacement in (
        ("upload-skipped", "false"),
        ("upload-any-failure", "${{ failure() }}"),
        ("upload-success", "${{ success() }}"),
        ("upload-always", "${{ always() }}"),
        ("upload-other-gate", "${{ failure() && steps.flake_output_contract.conclusion == 'failure' }}"),
        ("upload-outcome", "${{ failure() && steps.cargo_registry_contract.outcome == 'failure' }}"),
        ("upload-cancelled", "${{ always() && steps.cargo_registry_contract.conclusion == 'failure' }}"),
    ):
        mutate_step(label, artifact, f"if: {CONDITION}", f"if: {replacement}")
    mutate_step("upload-duplicate-if", artifact, f"if: {CONDITION}", f"if: {CONDITION}\n        if: false")
    mutate_step("upload-duplicate-identical-if", artifact, f"if: {CONDITION}", f"if: {CONDITION}\n        if: {CONDITION}")
    mutate_step("upload-v3", artifact, "uses: actions/upload-artifact@v4", "uses: actions/upload-artifact@v3")
    mutate_step("upload-shell-mask", artifact, "uses: actions/upload-artifact@v4", "run: true")
    mutate_step("upload-failure-mask", artifact, "uses: actions/upload-artifact@v4", "continue-on-error: true\n        uses: actions/upload-artifact@v4")
    for label, replacement in (
        ("upload-persistent", ".result/test-logs/cargo-registry-contract.*.log"),
        ("upload-all-logs", "'**/*.log'"),
        ("upload-entire-temp", "${{ runner.temp }}/"),
        ("upload-all-attempts", "'${{ runner.temp }}/cargo-registry-contract-*/cargo-registry-contract.*.log'"),
        ("upload-no-attempt", "${{ runner.temp }}/cargo-registry-contract-${{ github.run_id }}/cargo-registry-contract.*.log"),
        ("upload-wrong-log", LOG_DIR + "/nix-flake-output-contract.*.log"),
        ("upload-sibling", LOG_DIR + "-prior/cargo-registry-contract.*.log"),
    ):
        mutate_step(label, artifact, f"path: {LOG_GLOB}", f"path: {replacement}")
    mutate_step("upload-duplicate-path", artifact, f"path: {LOG_GLOB}", f"path: {LOG_GLOB}\n          path: .result/")
    mutate_step("upload-duplicate-identical-path", artifact, f"path: {LOG_GLOB}", f"path: {LOG_GLOB}\n          path: {LOG_GLOB}")
    mutate_step("upload-missing-file-warn", artifact, "if-no-files-found: error", "if-no-files-found: warn")
    mutate_step("upload-missing-file-ignore", artifact, "if-no-files-found: error", "if-no-files-found: ignore")
    mutate_step("upload-missing-file-removed", artifact, "          if-no-files-found: error\n", "")
    mutate_step("upload-duplicate-missing-policy", artifact, "if-no-files-found: error", "if-no-files-found: error\n          if-no-files-found: error")
    mutate_step("upload-fixed-name", artifact, ARTIFACT_INPUTS["name"], "cargo-registry-failure")
    mutate_step("upload-name-no-attempt", artifact, ARTIFACT_INPUTS["name"], "cargo-registry-failure-${{ github.run_id }}")
    mutate_step("upload-loader-inherited", artifact, "LD_LIBRARY_PATH: ''", "LD_LIBRARY_PATH: /nix/store/unsafe/lib")
    mutate_step("upload-duplicate-loader", artifact, "LD_LIBRARY_PATH: ''", "LD_LIBRARY_PATH: ''\n          LD_LIBRARY_PATH: ''")
    mutate_step("upload-token", artifact, "LD_LIBRARY_PATH: ''", "LD_LIBRARY_PATH: ''\n          NIX_CONFIG: access-tokens = github.com=token")
    mutate_step("upload-hidden-broadening", artifact, "if-no-files-found: error", "if-no-files-found: error\n          include-hidden-files: true")
    for label, mutated_just in (
        ("fast-just-disconnected", replace_once(justfile, '    @"{{root-dir}}/tests/cargo-registry-failure-artifact-contract-test"', "    @true", "fast-just-disconnected")),
        ("gate-just-disconnected", replace_once(justfile, '    @"{{root-dir}}/tests/cargo-registry-contract-test"', "    @true", "gate-just-disconnected")),
        ("fast-just-extra-command", replace_once(justfile, '    @"{{root-dir}}/tests/cargo-registry-failure-artifact-contract-test"', '    @true\n    @"{{root-dir}}/tests/cargo-registry-failure-artifact-contract-test"', "fast-just-extra-command")),
        ("gate-just-extra-command", replace_once(justfile, '    @"{{root-dir}}/tests/cargo-registry-contract-test"', '    @true\n    @"{{root-dir}}/tests/cargo-registry-contract-test"', "gate-just-extra-command")),
    ):
        cases.append((label, workflow, mutated_just, gate_wrapper, source_wrapper))
    cases.append((
        "gate-wrapper-mask", workflow, justfile,
        replace_once(gate_wrapper, 'python3 "${root}/tests/cargo_registry_contract.py" >"$log_file" 2>&1 || fail',
                     'python3 "${root}/tests/cargo_registry_contract.py" >"$log_file" 2>&1 || true',
                     "gate-wrapper-mask"),
        source_wrapper,
    ))
    cases.append((
        "fast-wrapper-mask", workflow, justfile, gate_wrapper,
        replace_once(source_wrapper, 'python3 "${root}/tests/cargo_registry_failure_artifact_contract.py" >"$log_file" 2>&1 || fail',
                     'python3 "${root}/tests/cargo_registry_failure_artifact_contract.py" >"$log_file" 2>&1 || true',
                     "fast-wrapper-mask"),
    ))

    rejected = 0
    for label, mutated_workflow, mutated_just, mutated_gate, mutated_source in cases:
        require(
            (mutated_workflow, mutated_just, mutated_gate, mutated_source)
            != (workflow, justfile, gate_wrapper, source_wrapper),
            f"{label}: hostile mutation did not change source",
        )
        if mutated_workflow != workflow:
            require(isinstance(yaml.safe_load(mutated_workflow), dict), f"{label}: mutant must remain YAML-valid")
        try:
            validate_sources(mutated_workflow, mutated_just, mutated_gate, mutated_source)
        except ContractError as error:
            require(
                not label.startswith("lint-condition-") or LINT_CONDITION_REFUSAL in str(error),
                f"{label}: mutant refused for another reason: {error}",
            )
            require(
                SOURCE in str(error)
                or "Justfile must expose" in str(error)
                or "wrapper must" in str(error),
                f"{label}: mutant rejected outside its contract: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"{SOURCE}: accepted hostile mutation {label}")
    return rejected


def render(template: str, temp: Path, *, attempt: str = "2") -> Path:
    """Substitute only the three pinned GitHub context variables."""

    return Path(
        template.replace("${{ runner.temp }}", str(temp))
        .replace("${{ github.run_id }}", "35000000000")
        .replace("${{ github.run_attempt }}", attempt)
    )


def assert_failure_runtime(workflow: str) -> int:
    """A real failed wrapper selects one complete current log, never stale."""

    with tempfile.TemporaryDirectory(prefix="ah-cargo-registry-failure-") as raw:
        temp = Path(raw)
        runner_temp = temp / "runner-temp"
        bin_dir = temp / "bin"
        bin_dir.mkdir()
        parsed_steps = yaml.safe_load(workflow)["jobs"]["lint"]["steps"]
        gate = next(step for step in parsed_steps if step.get("name") == GATE_NAME)
        artifact = next(step for step in parsed_steps if step.get("name") == ARTIFACT_NAME)
        log_dir = render(gate["env"]["AH_TEST_LOG_DIR"], runner_temp)
        artifact_path = render(artifact["with"]["path"], runner_temp)
        prior_dir = render(gate["env"]["AH_TEST_LOG_DIR"], runner_temp, attempt="1")
        persistent_dir = temp / "workspace/.result/test-logs"
        prior_dir.mkdir(parents=True)
        persistent_dir.mkdir(parents=True)
        stale = (
            persistent_dir / "cargo-registry-contract.historical.log",
            persistent_dir / "cargo-registry-contract.zero.log",
            prior_dir / "cargo-registry-contract.prior.log",
        )
        stale[0].write_text("historical failure: must not upload\n", encoding="utf-8")
        stale[1].write_bytes(b"")
        stale[2].write_text("prior attempt: must not upload\n", encoding="utf-8")
        stale_content = {path: path.read_bytes() for path in stale}
        require(not log_dir.exists(), f"{SOURCE}: current attempt directory was not fresh")
        fake_python = bin_dir / "python3"
        header = b"fixture: Cargo registry FOD policy failed\n"
        footer = b"\nEND-OF-FAILURE-LOG\n"
        payload_size = 23_138_266
        fake_python.write_text(
            "#!/bin/sh\n"
            "printf 'fixture: Cargo registry FOD policy failed\\n'\n"
            "head -c 23138266 /dev/zero | tr '\\000' 'X'\n"
            "printf '\\nEND-OF-FAILURE-LOG\\n'\n"
            "exit 23\n",
            encoding="utf-8",
        )
        fake_python.chmod(0o755)
        result = subprocess.run(
            ["bash", str(GATE_WRAPPER)],
            cwd=ROOT,
            env={
                "PATH": f"{bin_dir}:{os.environ.get('PATH', '/usr/bin:/bin')}",
                "AH_TEST_LOG_DIR": str(log_dir),
            },
            capture_output=True,
            text=True,
            check=False,
        )
        current = list(log_dir.glob("cargo-registry-contract.*.log"))
        selected = list(artifact_path.parent.glob(artifact_path.name))
        require(len(current) == 1, f"{SOURCE}: failed gate did not write exactly one current unique log")
        with current[0].open("rb") as log:
            first = log.read(len(header))
            log.seek(-len(footer), os.SEEK_END)
            last = log.read()
        require(
            result.returncode == 1
            and result.stdout == ""
            and len(current) == 1
            and selected == current
            and artifact_path.parent == log_dir
            and current[0].stat().st_size == len(header) + payload_size + len(footer)
            and first == header
            and last == footer
            and str(current[0]) in result.stderr
            and f"({current[0].stat().st_size} bytes)" in result.stderr,
            f"{SOURCE}: nonzero gate or one complete current log was lost: {result.stderr}",
        )
        require(
            all(path.read_bytes() == content and path not in selected for path, content in stale_content.items()),
            f"{SOURCE}: persistent/zero-byte/prior-attempt logs were touched or selected",
        )
    return 1


def main() -> None:
    workflow = read(WORKFLOW)
    justfile = read(JUSTFILE)
    gate_wrapper = read(GATE_WRAPPER)
    source_wrapper = read(SOURCE_WRAPPER)
    validate_sources(workflow, justfile, gate_wrapper, source_wrapper)
    mutants = assert_mutations_rejected(workflow, justfile, gate_wrapper, source_wrapper)
    runtime = assert_failure_runtime(workflow)
    print(f"validated Cargo registry failure artifact: {mutants} hostile source mutations, {runtime} isolated failure runtime")


if __name__ == "__main__":
    try:
        main()
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        raise SystemExit(1) from error
