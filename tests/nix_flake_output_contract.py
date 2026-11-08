#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Executable contract for current CLI flake outputs and installer evaluation."""

from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path

import yaml


ROOT = Path(__file__).resolve().parents[1]

# Reviewed current-release identity, independent of the mutable lock under test.
PLATFORM_REV = "0c42ff5e1bb011c6a6dbd4104500270d1360db71"
PLATFORM_NAR = "sha256-NSJ60OHn6ufjlTR6P7CGtEjlJR8iMcPou38kXkzVfiE="
PLATFORM_LAST_MODIFIED = 1794101096

WORKFLOW = ROOT / ".github/workflows/cloud-adapter-mocks.yml"
MOCK_RUNNER = ROOT / "tests/mock-cloud/run.sh"
MOCK_TOOLS = ROOT / "tests/mock-cloud/mocks.nix"
MOCK_README = ROOT / "tests/mock-cloud/README.md"
GENERATOR = ROOT / "scripts/generate-install-script.sh"
HELPER = ROOT / "scripts/nix-pkg-build.sh"
OVERRIDE_SHIM = ROOT / "scripts/nix-override-shim.sh"
NIX_CI_WORKFLOW = ROOT / ".github/workflows/nix-ci.yml"
CI_WORKFLOW = ROOT / ".github/workflows/ci.yml"
JUSTFILE = ROOT / "Justfile"
NIX_FLAKE_WRAPPER = ROOT / "tests/nix-flake-output-contract-test"
LINT_LOG_DIR = "${{ runner.temp }}/nix-flake-output-contract-${{ github.run_id }}-${{ github.run_attempt }}"
LINT_LOG_GLOB = f"{LINT_LOG_DIR}/nix-flake-output-contract.*.log"

# Every executable line of the reviewed local platform shim is sealed below,
# not merely a few ordered snippets. A future behavioral shim edit must update
# this digest in a reviewed contract change. Full-line comments are excluded so
# comment-only copies of required commands cannot authorize an executable path.
EXPECTED_PLATFORM_SHIM_ACTIVE_SHA256 = "865383891d30d311c7a2c72cf311456c1048556c14adcc55c74d58a525534581"

# This wrapper is the required lint CI entrypoint. Its first oracle checks the
# remaining executable commands here, so a commented, reordered, or masked
# WebUI source oracle / real Nix evaluation cannot quietly disappear.
EXPECTED_WRAPPER_ACTIVE = r'''
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
log_dir="${AH_TEST_LOG_DIR:-${root}/.result/test-logs}"
mkdir -p "$log_dir"
log_file="$(mktemp "${log_dir}/nix-flake-output-contract.XXXXXX.log")"
fail() {
printf 'Nix flake-output contract regression failed; log: %s (%s bytes)\n' \
"$log_file" "$(wc -c <"$log_file")" >&2
exit 1
}
python3 "${root}/tests/nix_flake_output_contract.py" >"$log_file" 2>&1 || fail
python3 "${root}/tests/webui_csr_deps_contract.py" >>"$log_file" 2>&1 || fail
(cd "$root" && nix derivation show .#webui-csr-deps) >>"$log_file" 2>&1 || fail
printf 'ok: executable Nix outputs and cross-platform WebUI dependency pins fail closed\n'
'''.strip().splitlines()

LINUX_PATTERN = ".#packages.{system}.agent-harbor"
DARWIN_PATTERN = ".#packages.{system}.ah"
AGENTS_PATTERN = ".#packages.{system}.ah-agents"
STALE_OUTPUT = "agent-harbor-cli"

EXPECTED_PUBLISHER_RUNS = {
    ("cloud-adapter-mocks.yml", "mocks"): (
        "source ./scripts/nix-override-shim.sh\n"
        "nix build .#agent-harbor --print-build-logs\n"
        'echo "AH_BIN=$(realpath result/bin/ah)" >> "$GITHUB_ENV"\n'
    ),
    ("nix-ci.yml", "build-devshell"): (
        './scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default"'
    ),
    ("nix-ci.yml", "build-package"): (
        "mkdir -p /tmp/build-metadata\n"
        "# Build install-script payload package.\n"
        "# Linux uses the unified agent-harbor package so installers include\n"
        "# ah and ah-fs-snapshots-daemon (required for snapshot daemon unit setup).\n"
        'MAIN_PKG=".#packages.${{ matrix.system }}.default"\n'
        'if [[ "${{ matrix.system }}" == "x86_64-linux" ]]; then\n'
        '  MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor"\n'
        "fi\n"
        "\n"
        "./scripts/nix-pkg-build.sh metadata \\\n"
        "  --output /tmp/build-metadata/${{ matrix.system }}.json \\\n"
        '  "$MAIN_PKG"\n'
        "# Build ah-agents bundle (for --with-agents install option)\n"
        "./scripts/nix-pkg-build.sh metadata \\\n"
        "  --output /tmp/build-metadata/${{ matrix.system }}-agents.json \\\n"
        '  ".#packages.${{ matrix.system }}.ah-agents"\n'
    ),
}
EXPECTED_LINUX_MIGRATOR_RUN = "just test-ah-migrate-reproducibility"
EXPECTED_TOKEN_CONFINEMENT_RUN = (
    'if [[ -n "${NIX_CONFIG:-}" ]]; then\n'
    '  echo "Private-source Nix token escaped setup" >&2\n'
    '  exit 1\n'
    'fi\n'
)


class ContractError(RuntimeError):
    """A contract assertion failed."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8")


def validate_required_wrapper(wrapper: str) -> None:
    executable = [
        line.strip()
        for line in wrapper.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    require(
        executable == EXPECTED_WRAPPER_ACTIVE,
        "required flake-output wrapper must execute both source oracles and real Nix derivation evaluation exactly, in order, with failure propagation",
    )


def indentation(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def job_block(text: str, name: str, source: str) -> str:
    """Return one top-level Actions job without parsing untrusted YAML."""

    lines = text.splitlines()
    starts = [
        index
        for index, line in enumerate(lines)
        if indentation(line) == 2 and line.strip() == f"{name}:"
    ]
    require(len(starts) == 1, f"{source}: expected exactly one {name!r} job")
    start = starts[0]
    end = start + 1
    while end < len(lines):
        line = lines[end]
        if line.strip() and indentation(line) <= 2:
            break
        end += 1
    return "\n".join(lines[start:end])


def step_block(text: str, name: str, source: str) -> str:
    """Return one named Actions step from an already isolated job block."""

    lines = text.splitlines()
    marker = f"- name: {name}"
    starts = [index for index, line in enumerate(lines) if line.strip() == marker]
    require(len(starts) == 1, f"{source}: expected exactly one step named {name!r}")
    start = starts[0]
    step_indent = indentation(lines[start])
    end = start + 1
    while end < len(lines):
        line = lines[end]
        if line.strip().startswith("- ") and indentation(line) == step_indent:
            break
        end += 1
    return "\n".join(lines[start:end])


def step_controls(step: str) -> list[str]:
    """Extract condition/failure-masking controls from one isolated step."""

    return [
        line.strip()
        for line in step.splitlines()
        if line.strip().startswith(("if:", "continue-on-error:"))
    ]


def step_property_lines(step: str, key: str) -> list[str]:
    """Read only step-level YAML keys, not comments or nested text."""

    return [
        line.strip()
        for line in step.splitlines()
        if indentation(line) == 8 and line.strip().startswith(f"{key}:")
    ]


def parsed_workflow_step(workflow: str, *, job_name: str, step_name: str) -> dict:
    """Return one named step from a YAML-valid workflow."""

    try:
        document = yaml.safe_load(workflow)
    except yaml.YAMLError as error:
        raise ContractError(f"invalid workflow YAML: {error}") from error
    require(isinstance(document, dict), "workflow must parse as a mapping")
    jobs = document.get("jobs")
    require(isinstance(jobs, dict), "workflow must retain jobs")
    job = jobs.get(job_name)
    require(isinstance(job, dict), f"workflow lost {job_name}")
    steps = job.get("steps")
    require(isinstance(steps, list), f"workflow lost {job_name} steps")
    matches = [
        step
        for step in steps
        if isinstance(step, dict) and step.get("name") == step_name
    ]
    require(len(matches) == 1, f"workflow lost {job_name}/{step_name}")
    return matches[0]


def require_valid_mutant_step_control(
    workflow: str,
    *,
    job_name: str,
    step_name: str,
    control_name: str,
    expected: bool,
) -> None:
    """Prove a hostile control changes the intended YAML-valid step."""

    step = parsed_workflow_step(workflow, job_name=job_name, step_name=step_name)
    require(
        step.get(control_name) is expected,
        f"hostile control did not affect {job_name}/{step_name}/{control_name}",
    )


def validate_setup_nix_with_adjacency(step: str, source: str) -> None:
    """The shared Attic contract requires with: immediately below setup uses:."""

    lines = step.splitlines()
    action = "uses: metacraft-labs/devops-modules/.github/setup-nix@dev"
    action_indexes = [
        index for index, line in enumerate(lines) if line.strip() == action
    ]
    require(
        len(action_indexes) == 1,
        f"{source}: expected one effective shared Setup Nix action",
    )
    index = action_indexes[0]
    require(
        index + 1 < len(lines)
        and lines[index + 1].strip() == "with:"
        and indentation(lines[index + 1]) == indentation(lines[index]),
        f"{source}: Setup Nix with mapping must be immediately adjacent below uses",
    )


def setup_env_before_with_mutant(block: str) -> str:
    """Recreate the rejected token-env-before-inputs ordering, YAML-valid."""

    inputs = (
        "        with:\n"
        "          attic-token: ${{ secrets.ATTIC_PULL_TOKEN }}\n"
        "          trusted-public-keys: ${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}\n"
        "          substituters: ${{ vars.ATTIC_SUBSTITUTER }}\n"
        "          devshell: default\n"
    )
    token_env = (
        "        env:\n"
        "          NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}\n"
    )
    require(
        block.count(inputs) == 1 and block.count(token_env) == 1,
        "missing exact Setup Nix reordering fixture",
    )
    return block.replace(inputs, "", 1).replace(token_env, token_env + inputs, 1)


def validate_authenticated_checkout(
    workflow: str,
    *,
    workflow_name: str,
    job_name: str,
    publisher_name: str,
    reproducibility_gate_name: str | None = None,
) -> str:
    """Validate token scope, checkout disposal, and exact source-step ordering."""

    source = f"{workflow_name}/{job_name}"
    job = job_block(workflow, job_name, workflow_name)
    token_step = step_block(job, "Generate token for internal submodules", source)
    checkout_step = step_block(job, "Checkout code with internal submodules", source)
    setup_step = step_block(job, "Setup Nix", source)
    confinement_step = (
        step_block(job, "Verify ephemeral Nix fetch token confinement", source)
        if workflow_name == "nix-ci.yml"
        else None
    )
    publisher_step = step_block(job, publisher_name, source)
    reproducibility_gate = (
        step_block(job, reproducibility_gate_name, source)
        if reproducibility_gate_name is not None
        else None
    )

    require(
        job.index(token_step)
        < job.index(checkout_step)
        < job.index(setup_step)
        < job.index(publisher_step),
        f"{source}: token, checkout, setup, and publisher steps are out of order",
    )
    mandatory_steps = [
        ("Generate token for internal submodules", token_step),
        ("Checkout code with internal submodules", checkout_step),
        ("Setup Nix", setup_step),
        (publisher_name, publisher_step),
    ]
    if confinement_step is not None:
        mandatory_steps.append(("Verify ephemeral Nix fetch token confinement", confinement_step))
    for step_name, mandatory_step in mandatory_steps:
        require(
            step_controls(mandatory_step) == [],
            f"{source}: mandatory {step_name!r} must run unconditionally and propagate failure",
        )
    for mandatory_step, expected_action in (
        (token_step, "uses: actions/create-github-app-token@v3"),
        (checkout_step, "uses: actions/checkout@v5"),
        (setup_step, "uses: metacraft-labs/devops-modules/.github/setup-nix@dev"),
    ):
        require(
            step_property_lines(mandatory_step, "uses") == [expected_action]
            and step_property_lines(mandatory_step, "run") == [],
            f"{source}: mandatory action must have exactly one reviewed step-level uses key",
        )
    if workflow_name == "nix-ci.yml":
        validate_setup_nix_with_adjacency(setup_step, source)
    require(
        len(step_property_lines(publisher_step, "run")) == 1
        and step_property_lines(publisher_step, "uses") == [],
        f"{source}: mandatory publisher must have exactly one step-level run key",
    )
    publisher_run = parsed_workflow_step(
        workflow, job_name=job_name, step_name=publisher_name
    ).get("run")
    require(
        publisher_run == EXPECTED_PUBLISHER_RUNS[(workflow_name, job_name)],
        f"{source}: publisher run must match the exact reviewed command",
    )
    if reproducibility_gate is not None:
        require(
            job.index(setup_step)
            < job.index(reproducibility_gate)
            < job.index(publisher_step),
            f"{source}: reproducibility gate must precede the publisher after authenticated setup",
        )
        require(
            step_controls(reproducibility_gate)
            == ["if: matrix.system == 'x86_64-linux'"],
            f"{source}: Linux migrator gate must use only its exact matrix condition and propagate failure",
        )
        require(
            len(step_property_lines(reproducibility_gate, "run")) == 1
            and step_property_lines(reproducibility_gate, "uses") == [],
            f"{source}: Linux migrator gate must have exactly one step-level run key",
        )
        gate_run = parsed_workflow_step(
            workflow, job_name=job_name, step_name=reproducibility_gate_name
        ).get("run")
        require(
            gate_run == EXPECTED_LINUX_MIGRATOR_RUN,
            f"{source}: Linux migrator run must match the exact reviewed command",
        )
        require(
            reproducibility_gate.count(
                "AH_PLATFORM_DIR: ${{ github.workspace }}/platform"
            )
            == 1
            and reproducibility_gate.count("AH_PLATFORM_DIR") == 1
            and "if: matrix.system == 'x86_64-linux'" in reproducibility_gate
            and "run: just test-ah-migrate-reproducibility" in reproducibility_gate,
            f"{source}: reproducibility gate must use the exact authenticated Linux platform source",
        )
    required_token_lines = (
        "uses: actions/create-github-app-token@v3",
        "id: submodule-token",
        "app-id: ${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
        "private-key: ${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
        "owner: ${{ github.repository_owner }}",
        "repositories: |",
        "agent-harbor",
        "agent-harbor-public",
        "platform",
        "permission-contents: read",
    )
    token_lines = [line.strip() for line in token_step.splitlines() if line.strip()]
    for line in required_token_lines:
        require(
            token_lines.count(line) == 1,
            f"{source}: token step must contain {line!r} exactly once",
        )
    repositories_index = token_lines.index("repositories: |")
    permission_index = token_lines.index("permission-contents: read")
    require(
        token_lines[repositories_index + 1 : permission_index]
        == ["agent-harbor", "agent-harbor-public", "platform"],
        f"{source}: App token repository scope changed",
    )
    require(
        [line for line in token_lines if line.startswith("permission-")]
        == ["permission-contents: read"],
        f"{source}: App token permission scope changed",
    )
    require(
        "permission-contents: write" not in token_step,
        f"{source}: submodule token must not receive write access",
    )
    require(
        "uses: actions/checkout@v5" in checkout_step
        and "submodules: recursive" in checkout_step
        and "token: ${{ steps.submodule-token.outputs.token }}" in checkout_step
        and "persist-credentials: false" in checkout_step,
        f"{source}: recursive checkout must consume and discard the App token",
    )
    require(
        job.count("${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}") == 1
        and job.count("${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}") == 1
        and job.count("${{ steps.submodule-token.outputs.token }}")
        == (2 if confinement_step is not None else 1),
        f"{source}: submodule credentials escaped token/checkout/temporary setup steps",
    )
    require(
        "uses: metacraft-labs/devops-modules/.github/setup-nix@dev" in setup_step,
        f"{source}: authenticated checkout must precede the shared setup action",
    )
    require(
        publisher_step.count("AH_PLATFORM_DIR: ${{ github.workspace }}/platform") == 1
        and publisher_step.count("AH_PLATFORM_DIR") == 1,
        f"{source}: publisher must select the authenticated platform checkout",
    )
    job_without_publisher = job.replace(publisher_step, "", 1)
    if reproducibility_gate is not None:
        job_without_publisher = job_without_publisher.replace(
            reproducibility_gate, "", 1
        )
    require(
        "AH_PLATFORM_DIR" not in job_without_publisher,
        f"{source}: AH_PLATFORM_DIR escaped the authorized source steps",
    )
    if confinement_step is not None:
        parsed_setup = parsed_workflow_step(
            workflow, job_name=job_name, step_name="Setup Nix"
        )
        require(
            parsed_setup.get("env")
            == {"NIX_CONFIG": "access-tokens = github.com=${{ steps.submodule-token.outputs.token }}"}
            and "nix-github-token:" not in setup_step,
            f"{source}: private Nix devshell fetch may use only temporary App-token setup environment",
        )
        parsed_confinement = parsed_workflow_step(
            workflow,
            job_name=job_name,
            step_name="Verify ephemeral Nix fetch token confinement",
        )
        require(
            step_property_lines(confinement_step, "run") == ["run: |"]
            and step_property_lines(confinement_step, "uses") == []
            and parsed_confinement.get("run") == EXPECTED_TOKEN_CONFINEMENT_RUN
            and "env" not in parsed_confinement,
            f"{source}: Nix setup token confinement must execute the exact fixed-diagnostic guard",
        )
        require(
            job.index(confinement_step)
            < job.index(reproducibility_gate or publisher_step)
            and job.count("NIX_CONFIG: access-tokens = github.com=") == 1
            and "submodule-token.outputs.token" not in confinement_step
            + (reproducibility_gate or "") + publisher_step,
            f"{source}: temporary Nix token reached publisher/gate or skipped confinement",
        )
    else:
        require(
            "submodule-token.outputs.token"
            not in setup_step + (reproducibility_gate or "") + publisher_step,
            f"{source}: checkout token reached a post-checkout step",
        )
    return publisher_step


def validate_lint_private_source(ci: str) -> None:
    """Keep the required lint derivation gate on one authenticated source."""

    source = "ci.yml/lint private source"
    job = job_block(ci, "lint", "ci.yml")
    token = step_block(job, "Generate token for internal submodules", source)
    checkout = step_block(job, "Checkout code with internal submodules", source)
    setup = step_block(job, "Setup Nix", source)
    confinement = step_block(job, "Verify ephemeral Nix fetch token confinement", source)
    gate = step_block(job, "Verify executable Nix flake outputs", source)
    require(
        job.index(token) < job.index(checkout) < job.index(setup)
        < job.index(confinement) < job.index(gate),
        f"{source}: token, checkout, devshell setup, confinement, and real derivation gate must run in order",
    )
    require(
        [line.strip() for line in job.splitlines() if indentation(line) == 4 and line.strip().startswith("if:")] == []
        and "continue-on-error:" not in job,
        f"{source}: required lint job cannot be conditional or allowed to fail",
    )

    expected = (
        (
            token,
            "Generate token for internal submodules",
            "actions/create-github-app-token@v3",
            {
                "app-id": "${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
                "private-key": "${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
                "owner": "${{ github.repository_owner }}",
                "repositories": "agent-harbor\nagent-harbor-public\nplatform\n",
                "permission-contents": "read",
            },
        ),
        (
            checkout,
            "Checkout code with internal submodules",
            "actions/checkout@v5",
            {
                "submodules": "recursive",
                "token": "${{ steps.submodule-token.outputs.token }}",
                "persist-credentials": False,
            },
        ),
        (
            setup,
            "Setup Nix",
            "metacraft-labs/devops-modules/.github/setup-nix@dev",
            {
                "attic-token": "${{ secrets.ATTIC_PULL_TOKEN }}",
                "trusted-public-keys": "${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}",
                "substituters": "${{ vars.ATTIC_SUBSTITUTER }}",
                "devshell": "default",
            },
        ),
    )
    for block, name, action, inputs in expected:
        parsed = parsed_workflow_step(ci, job_name="lint", step_name=name)
        require(
            step_controls(block) == []
            and step_property_lines(block, "uses") == [f"uses: {action}"]
            and step_property_lines(block, "run") == []
            and parsed.get("uses") == action
            and parsed.get("with") == inputs,
            f"{source}: {name} must execute the exact unconditional read-only action and inputs",
        )
    validate_setup_nix_with_adjacency(setup, source)
    require(
        parsed_workflow_step(ci, job_name="lint", step_name="Generate token for internal submodules").get("id")
        == "submodule-token"
        and token.count("permission-contents: read") == 1
        and len([line for line in token.splitlines() if line.strip().startswith("permission-")]) == 1,
        f"{source}: installation token must carry only contents:read",
    )
    require(
        parsed_workflow_step(ci, job_name="lint", step_name="Setup Nix").get("env")
        == {"NIX_CONFIG": "access-tokens = github.com=${{ steps.submodule-token.outputs.token }}"}
        and "nix-github-token:" not in setup,
        f"{source}: Nix devshell may use the App token only as a temporary step environment",
    )
    parsed_confinement = parsed_workflow_step(
        ci, job_name="lint", step_name="Verify ephemeral Nix fetch token confinement"
    )
    require(
        step_controls(confinement) == []
        and len(step_property_lines(confinement, "run")) == 1
        and step_property_lines(confinement, "uses") == []
        and parsed_confinement.get("run") == EXPECTED_TOKEN_CONFINEMENT_RUN
        and "env" not in parsed_confinement,
        f"{source}: token confinement must execute unconditionally without echoing or masking the token",
    )
    parsed_gate = parsed_workflow_step(
        ci, job_name="lint", step_name="Verify executable Nix flake outputs"
    )
    require(
        step_controls(gate) == []
        and step_property_lines(gate, "id") == ["id: flake_output_contract"]
        and step_property_lines(gate, "run") == ["run: just test-nix-flake-output-contract"]
        and step_property_lines(gate, "uses") == []
        and parsed_gate.get("id") == "flake_output_contract"
        and parsed_gate.get("run") == "just test-nix-flake-output-contract"
        and parsed_gate.get("env") == {
            "AH_PLATFORM_DIR": "${{ github.workspace }}/platform",
            "AH_TEST_LOG_DIR": LINT_LOG_DIR,
        },
        f"{source}: required gate must evaluate the derivation under the exact checked-out platform and propagate failure",
    )
    require(
        job.count("${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}") == 1
        and job.count("${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}") == 1
        and job.count("${{ steps.submodule-token.outputs.token }}") == 2
        and job.count("AH_PLATFORM_DIR:") == 1
        and "AH_PLATFORM_DIR" not in job.replace(gate, "", 1),
        f"{source}: installation token or local-platform override escaped its authorized steps",
    )
    require(
        job.count("AH_TEST_LOG_DIR:") == 2
        and job.count(f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}") == 1
        and "AH_TEST_LOG_DIR" not in job.replace(gate, "", 1).replace(
            step_block(job, "Verify Cargo registry policy", source), "", 1
        ),
        f"{source}: required gates' run-attempt log directories escaped their steps",
    )


def validate_lint_failure_artifact(ci: str) -> None:
    """Publish only a failed required gate's unique, non-credential log.

    GitHub's failure() status function is needed here: without it, the default
    success() guard skips a diagnostic action after the required gate fails.
    The step conclusion additionally distinguishes this gate from an earlier
    setup/checkout failure. A run-attempt-specific runner temp directory keeps
    old persistent-workspace and rerun logs out of this artifact's contents.
    """

    source = "ci.yml/lint flake-output failure artifact"
    job = job_block(ci, "lint", "ci.yml")
    gate = step_block(job, "Verify executable Nix flake outputs", source)
    artifact = step_block(job, "Upload failed Nix flake-output contract log", source)
    parsed_job = yaml.safe_load(ci)["jobs"]["lint"]
    steps = parsed_job["steps"]

    def effective_step(name: str) -> dict:
        matches = [step for step in steps if isinstance(step, dict) and step.get("name") == name]
        require(len(matches) == 1, f"{source}: expected one effective {name} step")
        return matches[0]

    parsed_gate = effective_step("Verify executable Nix flake outputs")
    parsed_artifact = effective_step("Upload failed Nix flake-output contract log")
    condition = "${{ failure() && steps.flake_output_contract.conclusion == 'failure' }}"
    expected_inputs = {
        "name": "nix-flake-output-failure-${{ github.run_id }}-${{ github.run_attempt }}",
        "path": LINT_LOG_GLOB,
        "if-no-files-found": "error",
    }
    require(
        steps.index(parsed_artifact) == steps.index(parsed_gate) + 1
        and job.index(artifact) > job.index(gate),
        f"{source}: failure-only publication must immediately follow the mandatory gate",
    )
    require(
        set(parsed_gate) == {"name", "id", "env", "run"}
        and parsed_gate["id"] == "flake_output_contract"
        and step_property_lines(gate, "id") == ["id: flake_output_contract"]
        and parsed_gate.get("env") == {
            "AH_PLATFORM_DIR": "${{ github.workspace }}/platform",
            "AH_TEST_LOG_DIR": LINT_LOG_DIR,
        }
        and gate.count(f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}") == 1,
        f"{source}: required gate identity or fail-closed controls changed",
    )
    require(
        set(parsed_artifact) == {"name", "if", "uses", "env", "with"}
        and step_property_lines(artifact, "if") == [f"if: {condition}"]
        and parsed_artifact.get("if") == condition
        and "continue-on-error:" not in artifact,
        f"{source}: upload must run only after this gate fails, without failure masking",
    )
    require(
        step_property_lines(artifact, "uses") == ["uses: actions/upload-artifact@v4"]
        and step_property_lines(artifact, "run") == []
        and step_property_lines(artifact, "with") == ["with:"]
        and [
            line.strip().partition(":")[0]
            for line in artifact.splitlines()
            if indentation(line) == 10 and line.strip() and not line.lstrip().startswith("#")
        ] == [
            "LD_LIBRARY_PATH", "name", "path", "if-no-files-found"
        ]
        and parsed_artifact.get("uses") == "actions/upload-artifact@v4"
        and parsed_artifact.get("with") == expected_inputs,
        f"{source}: upload action, unique artifact name, exact run-attempt log glob, and missing-file policy must remain strict",
    )
    require(
        step_property_lines(artifact, "env") == ["env:"]
        and parsed_artifact.get("env") == {"LD_LIBRARY_PATH": ""}
        and "submodule-token.outputs.token" not in artifact
        and "NIX_CONFIG" not in artifact,
        f"{source}: diagnostic action may clean the Node loader path but cannot inherit an App token override",
    )
    require(
        job.count("${{ runner.temp }}") == 4
        and job.count("${{ github.run_id }}") == 6
        and job.count("${{ github.run_attempt }}") == 6
        and job.count(f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}") == 1
        and job.count(f"path: {LINT_LOG_GLOB}") == 1,
        f"{source}: gate log directory and artifact path must share the exact job/run-attempt identity",
    )


def validate_darwin_runner(workflow: str, *, job_name: str) -> None:
    """Pin each Darwin Nix job to the provisioned, non-mutating Mac host."""

    source = f"nix-ci.yml/{job_name}"
    job = job_block(workflow, job_name, "nix-ci.yml")
    lines = job.splitlines()
    marker = "- name: aarch64-darwin (macOS, self-hosted)"
    starts = [
        index
        for index, line in enumerate(lines)
        if indentation(line) == 10 and line.strip() == marker
    ]
    require(len(starts) == 1, f"{source}: expected exactly one Darwin matrix entry")
    start = starts[0]
    end = start + 1
    while end < len(lines):
        if lines[end].strip() and indentation(lines[end]) <= 10:
            break
        end += 1
    entry = [line.strip() for line in lines[start:end] if line.strip()]
    require(
        entry
        == [
            marker,
            "runner: [self-hosted, nix-darwin, aarch64-darwin]",
            "system: aarch64-darwin",
        ]
        and job.count("runs-on: ${{ matrix.runner }}") == 1,
        f"{source}: Darwin must use the exact provisioned runner selector",
    )
    job_conditions = [
        line.strip()
        for line in lines
        if indentation(line) == 4 and line.strip().startswith("if:")
    ]
    expected_conditions = (
        ["if: github.event_name != 'push'"] if job_name == "build-devshell" else []
    )
    require(
        job_conditions == expected_conditions and "continue-on-error:" not in job,
        f"{source}: Darwin CI must not be disabled or allowed to fail",
    )
    toolchain_step = step_block(job, "Verify macOS toolchain", source)
    require(
        job.index(toolchain_step)
        < job.index("- name: Generate token for internal submodules")
        and [line.strip() for line in toolchain_step.splitlines() if line.strip()]
        == [
            "- name: Verify macOS toolchain",
            "if: runner.os == 'macOS'",
            "shell: /bin/bash -e {0}",
            "run: |",
            "/usr/bin/xcode-select -p",
            "/usr/bin/xcrun --find swift",
        ]
        and job.count("Verify macOS toolchain") == 1,
        f"{source}: Mac preflight must be read-only and precede checkout",
    )


def write_executable(path: Path, contents: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(contents, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


def clean_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = os.environ.copy()
    for name in (
        "AH_BIN",
        "AH_PLATFORM_DIR",
        "BASH_ENV",
        "ENV",
        "GITHUB_OUTPUT",
        "NIX_CONFIG",
        "NO_COLOR",
    ):
        env.pop(name, None)
    for name in tuple(env):
        if name.startswith("BASH_FUNC_"):
            env.pop(name)
    env["NO_COLOR"] = "1"
    if extra:
        env.update(extra)
    return env


def run(
    argv: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: Path = ROOT,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        argv,
        cwd=cwd,
        env=env,
        check=False,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )


def validate_exact_platform_source_shim(shim: str) -> None:
    """Seal the complete effective shim and its clean pinned Git/NAR checks."""

    source = "exact platform source-NAR shim"
    active = "\n".join(
        line for line in shim.splitlines() if not line.lstrip().startswith("#")
    )
    required = (
        'superproject_root="$(git -C "$repo_root" rev-parse --show-toplevel 2>/dev/null)" || {',
        'lock_rev="$(jq -er',
        'lock_nar="$(jq -er',
        'lock_last_modified="$(jq -er',
        'gitlink="$(git -C "$repo_root" rev-parse HEAD:platform 2>/dev/null)" || {',
        'checkout_head="$(git -C "$platform_dir" rev-parse HEAD 2>/dev/null)" || {',
        'checkout_status="$(git -C "$platform_dir" status --porcelain --untracked-files=normal 2>/dev/null)" || {',
        'if [[ "$gitlink" != "$lock_rev" || "$checkout_head" != "$gitlink" || -n "$checkout_status" ]]; then',
        'fetched_metadata="$(',
        'AH_PLATFORM_DIR="$platform_dir" AH_PLATFORM_REV="$lock_rev" \\',
        'command nix eval --json --impure --expr \\',
        'builtins.fetchTree { type = "git"; url = "file://" + builtins.getEnv "AH_PLATFORM_DIR"; rev = builtins.getEnv "AH_PLATFORM_REV"; shallow = true; }',
        'fetched_nar="$(jq -er',
        'fetched_last_modified="$(jq -er',
        'if [[ "$fetched_nar" != "$lock_nar" || "$fetched_last_modified" != "$lock_last_modified" ]]; then',
        'AH_PLATFORM_OVERRIDE_REF="git+file:${platform_dir}?rev=${gitlink}&shallow=1"',
        # BPP-M2h: release calls evaluate an unchanged reference lock whose
        # platform entry names the authenticated local source, never the
        # canonical GitHub entry (release dry run 41732659870 got HTTP 404).
        "'.nodes.platform.locked |= {type: \"git\", url: $url, rev, narHash, lastModified, shallow: true}'",
        'ah_platform_source_ref || return 66',
        'if [[ "${AH_BUILD_CHANNEL:-}" == release ]]; then',
        # Nix refuses a --reference-lock-file path with a symlink in it, and on
        # macOS /tmp is one (release dry run 41948982353).
        'release_lock_dir="$(cd "${TMPDIR:-/tmp}" && pwd -P)" || {',
        'release_lock="$(mktemp "${release_lock_dir}/ah-platform-release-lock.XXXXXX")" || {',
        'if ! ah_platform_release_lock >"$release_lock"; then',
        'command nix "$@" --reference-lock-file "$release_lock" --no-update-lock-file || status=$?',
        'command nix "$@" --override-input platform "$AH_PLATFORM_OVERRIDE_REF"',
        'export -f ah_platform_source_error ah_platform_source_ref ah_platform_release_lock nix',
    )
    for fragment in required:
        require(
            active.count(fragment) == 1,
            f"{source}: expected one active occurrence of {fragment!r}",
        )
    require(
        "--override-input platform path:" not in active
        and '"path:${AH_PLATFORM_DIR}"' not in active,
        f"{source}: an unsealed path fallback is forbidden",
    )
    positions = [active.index(fragment) for fragment in required]
    require(
        positions == sorted(positions),
        f"{source}: Git identity, NAR authentication, override, and helper exports were reordered",
    )
    require(
        '  )" || {\n    ah_platform_source_error \'cannot authenticate local platform Git NAR\'\n    return 66' in active
        and 'gitlink="$(git -C "$repo_root" rev-parse HEAD:platform 2>/dev/null)" || {\n    ah_platform_source_error \'missing committed platform gitlink\'\n    return 66' in active
        and 'fetched_nar="$(jq -er \'.narHash\' <<<"$fetched_metadata")" || {\n    ah_platform_source_error \'missing authenticated local platform NAR\'\n    return 66' in active
        and 'fetched_last_modified="$(jq -er \'.lastModified\' <<<"$fetched_metadata")" || {\n    ah_platform_source_error \'missing authenticated local platform modification time\'\n    return 66' in active
        and 'if [[ "$fetched_nar" != "$lock_nar" || "$fetched_last_modified" != "$lock_last_modified" ]]; then\n    ah_platform_source_error' in active,
        f"{source}: Git/Nix metadata failures or mismatch must stop before publication",
    )
    require(
        hashlib.sha256(active.encode("utf-8")).hexdigest()
        == EXPECTED_PLATFORM_SHIM_ACTIVE_SHA256,
        f"{source}: unreviewed executable control flow in the complete shim",
    )


def validate_sources(overrides: dict[Path, str] | None = None) -> None:
    overrides = overrides or {}

    def source(path: Path) -> str:
        return overrides.get(path, read(path))

    workflow = source(WORKFLOW)
    mock_runner = source(MOCK_RUNNER)
    mock_tools = source(MOCK_TOOLS)
    mock_readme = source(MOCK_README)
    generator = source(GENERATOR)
    helper = source(HELPER)
    override_shim = source(OVERRIDE_SHIM)
    nix_ci = source(NIX_CI_WORKFLOW)
    ci = source(CI_WORKFLOW)
    justfile = source(JUSTFILE)
    wrapper = source(NIX_FLAKE_WRAPPER)

    validate_required_wrapper(wrapper)
    validate_lint_private_source(ci)
    validate_lint_failure_artifact(ci)
    validate_exact_platform_source_shim(override_shim)

    cloud_publisher = validate_authenticated_checkout(
        workflow,
        workflow_name="cloud-adapter-mocks.yml",
        job_name="mocks",
        publisher_name="Build ah",
    )
    devshell_publisher = validate_authenticated_checkout(
        nix_ci,
        workflow_name="nix-ci.yml",
        job_name="build-devshell",
        publisher_name="Build and push devshell to Attic",
    )
    package_publisher = validate_authenticated_checkout(
        nix_ci,
        workflow_name="nix-ci.yml",
        job_name="build-package",
        publisher_name="Build, push to Attic, and collect metadata",
        reproducibility_gate_name="Verify ah-migrate reproducibility",
    )
    for job_name in ("build-devshell", "build-package"):
        validate_darwin_runner(nix_ci, job_name=job_name)
    require(
        "ghcr.io/cirruslabs/macos-runner" not in nix_ci
        and "sudo xcodes" not in nix_ci,
        "Nix CI must not require an unavailable Cirrus app or mutate Xcode",
    )

    require(
        "nix build .#agent-harbor --print-build-logs" in cloud_publisher,
        "cloud-adapter workflow must build the exported .#agent-harbor output",
    )
    require(
        workflow.count("uses: actions/create-github-app-token@v3") == 1
        and workflow.count("permission-contents: read") == 1,
        "cloud-adapter workflow must mint one read-only submodule token",
    )
    require(
        "submodules: recursive" in workflow
        and "token: ${{ steps.submodule-token.outputs.token }}" in workflow
        and "persist-credentials: false" in workflow,
        "cloud-adapter workflow must authenticate then discard recursive checkout access",
    )
    require(
        "source ./scripts/nix-override-shim.sh" in cloud_publisher,
        "cloud-adapter build must override platform with its authenticated checkout",
    )
    require(
        'echo "AH_BIN=$(realpath result/bin/ah)" >> "$GITHUB_ENV"' in cloud_publisher,
        "cloud-adapter workflow must publish the built ah path",
    )
    require(
        'nix build "$REPO#agent-harbor" --no-link --print-out-paths' in mock_runner,
        "mock fallback must build the repository's agent-harbor output",
    )
    require(
        'if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then' in mock_runner,
        "mock runner must remain sourceable for executable fallback tests",
    )
    require(
        'return "$resolve_status"' in mock_runner,
        "mock runner must preserve fallback failures across the outer capture",
    )
    require(
        "builtins.readFile ../../flake.lock" in mock_tools
        and "builtins.fetchTree lock.nodes.${nixpkgsNode}.locked" in mock_tools,
        "mock tools must resolve nixpkgs from the repository flake lock",
    )
    require(
        "import <nixpkgs>" not in mock_tools,
        "mock tools must not depend on ambient NIX_PATH state",
    )
    require(
        "nix .#agent-harbor if AH_BIN is unset" in mock_readme,
        "mock README must document the current fallback output",
    )

    active_stale_sources = {
        WORKFLOW: workflow,
        MOCK_RUNNER: mock_runner,
        MOCK_README: mock_readme,
        GENERATOR: generator,
    }
    for path, contents in active_stale_sources.items():
        require(
            STALE_OUTPUT not in contents,
            f"active stale flake-output reference remains in {path.relative_to(ROOT)}",
        )

    for pattern in (LINUX_PATTERN, DARWIN_PATTERN, AGENTS_PATTERN):
        require(
            generator.count(f"'{pattern}'") == 1,
            f"installer generator must evaluate {pattern} exactly once",
        )
    for variable in ("linux_env", "darwin_env", "agents_env"):
        require(
            f"if {variable}=$(" in generator,
            f"installer generator must explicitly guard {variable} capture",
        )
    require(
        generator.count('exit "$eval_status"') == 3,
        "each installer evaluation must propagate its originating status",
    )
    require(
        'done <<<"$agents_env"' in generator,
        "agent paths must be parsed from a successful capture, not process substitution",
    )
    require(
        generator.index("mkdir -p") > generator.index('done <<<"$agents_env"'),
        "installer output directory must not be created before all evaluations succeed",
    )

    eval_start = helper.index("cmd_eval() {")
    eval_end = helper.index("# Command: stats", eval_start)
    eval_source = helper[eval_start:eval_end]
    require(
        "if store_path=$(nix eval --raw" in eval_source,
        "nix helper must explicitly guard nix eval",
    )
    require(
        'return "$eval_status"' in eval_source,
        "nix helper must preserve the nix eval status",
    )
    require(
        'if [[ -z "$store_path" ]]; then' in eval_source,
        "nix helper must reject an empty successful outPath",
    )
    require(
        eval_source.index("resolved_platforms+=(")
        < eval_source.index('output_path "$platform"'),
        "nix helper must resolve every platform before publishing output",
    )
    require(
        '*" build "* | *" bundle "* | *" eval "* | *" derivation show "*' in override_shim,
        "Nix override shim must cover build, bundle, eval, and derivation show",
    )
    require(
        'command nix "$@" --override-input platform "$AH_PLATFORM_OVERRIDE_REF"'
        in override_shim,
        "Nix override shim must replace platform with the exact local Git source",
    )
    require(
        'source "${script_dir}/nix-override-shim.sh"' in helper,
        "direct Nix helper calls must load the local-platform override",
    )
    require(
        'if [[ ! -d "${AH_PLATFORM_DIR}/crates" ]]; then' in helper,
        "Nix helper must fail closed when the selected platform checkout is absent",
    )
    require(
        nix_ci.count("uses: actions/create-github-app-token@v3") == 2,
        "both Nix publisher jobs must mint short-lived submodule tokens",
    )
    require(
        nix_ci.count("permission-contents: read") == 2,
        "Nix publisher submodule tokens must be read-only",
    )
    require(
        nix_ci.count("submodules: recursive") == 2,
        "both Nix publisher jobs must check out the platform submodule",
    )
    require(
        nix_ci.count("token: ${{ steps.submodule-token.outputs.token }}") == 2
        and nix_ci.count("persist-credentials: false") == 2,
        "both Nix publisher checkouts must use and discard the short-lived token",
    )
    require(
        nix_ci.count("AH_PLATFORM_DIR: ${{ github.workspace }}/platform") == 3,
        "both Nix publishers and the Linux reproducibility gate must select the checked-out platform",
    )
    require(
        './scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default"'
        in devshell_publisher,
        "devshell publisher must invoke the helper with its qualified output",
    )
    require(
        'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor"' in package_publisher
        and '".#packages.${{ matrix.system }}.ah-agents"' in package_publisher,
        "package publisher must retain both current qualified outputs",
    )
    require(
        "Verify executable Nix flake outputs" in ci
        and "run: just test-nix-flake-output-contract" in ci,
        "lint job must run the executable Nix flake-output contract",
    )
    require(
        "test-nix-flake-output-contract:" in justfile
        and 'tests/nix-flake-output-contract-test"' in justfile,
        "Justfile must expose the Nix flake-output contract",
    )


def assert_source_mutations_rejected() -> int:
    cases = (
        (WORKFLOW, ".#agent-harbor --print", ".#agent-harbor-cli --print"),
        (
            WORKFLOW,
            "source ./scripts/nix-override-shim.sh",
            ": # local override removed",
        ),
        (WORKFLOW, "permission-contents: read", "permission-contents: write"),
        (
            NIX_CI_WORKFLOW,
            "permission-contents: read",
            "permission-contents: read\n          permission-issues: write",
        ),
        (WORKFLOW, "persist-credentials: false", "persist-credentials: true"),
        (MOCK_RUNNER, '$REPO#agent-harbor"', '$REPO#agent-harbor-cli"'),
        (MOCK_RUNNER, 'return "$resolve_status"', 'fail "masked resolver failure"'),
        (
            MOCK_TOOLS,
            "import nixpkgsSource { inherit system; }",
            "import <nixpkgs> { inherit system; }",
        ),
        (GENERATOR, LINUX_PATTERN, ".#packages.{system}.agent-harbor-cli"),
        (MOCK_README, ".#agent-harbor if", ".#agent-harbor-cli if"),
        (CI_WORKFLOW, "Verify executable Nix flake outputs", "Verify outputs"),
        (GENERATOR, "if linux_env=$(", "linux_env=$("),
        (GENERATOR, "if darwin_env=$(", "darwin_env=$("),
        (GENERATOR, "if agents_env=$(", "agents_env=$("),
        (HELPER, "if store_path=$(nix eval --raw", "store_path=$(nix eval --raw"),
        (OVERRIDE_SHIM, '*" eval "*', '*" flake "*'),
        (
            HELPER,
            'source "${script_dir}/nix-override-shim.sh"',
            ": # local override removed",
        ),
        (
            NIX_CI_WORKFLOW,
            "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
            "AH_PLATFORM_DIR: /tmp/platform",
        ),
    )
    rejected = 0
    for path, needle, replacement in cases:
        original = read(path)
        require(
            needle in original,
            f"mutation fixture missing from {path.relative_to(ROOT)}",
        )
        mutant = original.replace(needle, replacement, 1)
        try:
            validate_sources({path: mutant})
        except (ContractError, ValueError):
            rejected += 1
        else:
            raise ContractError(
                f"source contract accepted hostile mutation in {path.relative_to(ROOT)}: "
                f"{needle!r}"
            )

    # The first oracle must also protect the required wrapper's later WebUI
    # source oracle and actual Nix derivation evaluation. Check the intended
    # wrapper rejection reason, not merely an incidental substring failure.
    webui_line = 'python3 "${root}/tests/webui_csr_deps_contract.py" >>"$log_file" 2>&1 || fail'
    derivation_line = '(cd "$root" && nix derivation show .#webui-csr-deps) >>"$log_file" 2>&1 || fail'
    wrapper_cases = (
        (webui_line + "\n", ""),
        (webui_line, "# " + webui_line),
        (webui_line, webui_line.replace("|| fail", "|| echo recovered")),
        (webui_line, webui_line.replace("|| fail", "|| exit 0")),
        (derivation_line + "\n", ""),
        (derivation_line, "# " + derivation_line),
        (derivation_line, derivation_line.replace("|| fail", "|| echo recovered")),
        (webui_line + "\n" + derivation_line, derivation_line + "\n" + webui_line),
        ("set -euo pipefail", "set +e"),
        ("exit 1\n}", "exit 0\n}"),
    )
    original_wrapper = read(NIX_FLAKE_WRAPPER)
    for needle, replacement in wrapper_cases:
        require(needle in original_wrapper, f"required-wrapper mutation fixture missing: {needle!r}")
        mutant = original_wrapper.replace(needle, replacement, 1)
        try:
            validate_sources({NIX_FLAKE_WRAPPER: mutant})
        except ContractError as error:
            require(
                "required flake-output wrapper" in str(error),
                f"required-wrapper hostile mutation rejected for the wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"required wrapper accepted hostile mutation: {needle!r}")

    for path, job_name in (
        (WORKFLOW, "mocks"),
        (NIX_CI_WORKFLOW, "build-devshell"),
        (NIX_CI_WORKFLOW, "build-package"),
    ):
        original = read(path)
        job = job_block(original, job_name, path.name)
        checkout = step_block(
            job,
            "Checkout code with internal submodules",
            f"{path.name}/{job_name}",
        )
        setup = step_block(job, "Setup Nix", f"{path.name}/{job_name}")
        placeholder = f"__HOSTILE_CHECKOUT_REORDER_{job_name}__"
        mutant = original.replace(checkout, placeholder, 1)
        mutant = mutant.replace(setup, checkout, 1).replace(placeholder, setup, 1)
        try:
            validate_sources({path: mutant})
        except (ContractError, ValueError):
            rejected += 1
        else:
            raise ContractError(
                f"source contract accepted setup before authenticated checkout in "
                f"{path.name}/{job_name}"
            )

    # The Linux ah-migrate source gate is the one additional package-job step
    # allowed to see the authenticated platform checkout. Keep that exception
    # exact rather than allowing job-scoped credentials or source overrides.
    original = read(NIX_CI_WORKFLOW)
    job = job_block(original, "build-package", NIX_CI_WORKFLOW.name)
    source = f"{NIX_CI_WORKFLOW.name}/build-package"
    gate = step_block(job, "Verify ah-migrate reproducibility", source)
    publisher = step_block(job, "Build, push to Attic, and collect metadata", source)
    upload = step_block(job, "Upload ah-migrate reproducibility log", source)
    gate_mutations = (
        (
            "wrong-reproducibility-source",
            gate.replace(
                "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
                "AH_PLATFORM_DIR: /tmp/platform",
                1,
            ),
        ),
        (
            "reproducibility-on-darwin",
            gate.replace(
                "if: matrix.system == 'x86_64-linux'",
                "if: matrix.system == 'aarch64-darwin'",
                1,
            ),
        ),
        (
            "bypass-reproducibility-command",
            gate.replace(
                "run: just test-ah-migrate-reproducibility",
                "run: true",
                1,
            ),
        ),
        (
            "checkout-token-escapes-to-reproducibility",
            gate.replace(
                "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
                "AH_PLATFORM_DIR: ${{ github.workspace }}/platform\n"
                "          CI_SUBMODULE_TOKEN: ${{ steps.submodule-token.outputs.token }}",
                1,
            ),
        ),
        (
            "duplicate-reproducibility-source-override",
            gate.replace(
                "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
                "AH_PLATFORM_DIR: ${{ github.workspace }}/platform\n"
                "          AH_PLATFORM_DIR: /tmp/platform",
                1,
            ),
        ),
    )
    for name, hostile_gate in gate_mutations:
        require(hostile_gate != gate, f"missing {name} mutation fixture")
        mutant = original.replace(gate, hostile_gate, 1)
        try:
            validate_sources({NIX_CI_WORKFLOW: mutant})
        except (ContractError, ValueError):
            rejected += 1
        else:
            raise ContractError(f"source contract accepted {name}")

    mutant_upload = upload.replace(
        "- name: Upload ah-migrate reproducibility log",
        "- name: Upload ah-migrate reproducibility log\n"
        "        env:\n"
        "          AH_PLATFORM_DIR: /tmp/platform",
        1,
    )
    require(mutant_upload != upload, "missing extra-source-env mutation fixture")
    try:
        validate_sources({NIX_CI_WORKFLOW: original.replace(upload, mutant_upload, 1)})
    except (ContractError, ValueError):
        rejected += 1
    else:
        raise ContractError(
            "source contract accepted source override outside authorized steps"
        )

    mutant_publisher = publisher.replace(
        "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
        "AH_PLATFORM_DIR: ${{ github.workspace }}/platform\n"
        "          AH_PLATFORM_DIR: /tmp/platform",
        1,
    )
    require(
        mutant_publisher != publisher,
        "missing duplicate-publisher-source mutation fixture",
    )
    try:
        validate_sources(
            {NIX_CI_WORKFLOW: original.replace(publisher, mutant_publisher, 1)}
        )
    except (ContractError, ValueError):
        rejected += 1
    else:
        raise ContractError(
            "source contract accepted duplicate source override in publisher"
        )

    reordered = original.replace(gate, "__HOSTILE_REPRO_GATE_REORDER__", 1)
    reordered = reordered.replace(publisher, gate, 1).replace(
        "__HOSTILE_REPRO_GATE_REORDER__", publisher, 1
    )
    try:
        validate_sources({NIX_CI_WORKFLOW: reordered})
    except (ContractError, ValueError):
        rejected += 1
    else:
        raise ContractError(
            "source contract accepted reproducibility after the publisher"
        )

    # Both Darwin matrix cells must use the existing org Mac fleet, not a
    # runner requiring an uninstalled GitHub app or an under-specified host.
    for job_name in ("build-devshell", "build-package"):
        job = job_block(original, job_name, NIX_CI_WORKFLOW.name)
        darwin_source = f"{NIX_CI_WORKFLOW.name}/{job_name}"
        runner = "runner: [self-hosted, nix-darwin, aarch64-darwin]"
        preflight = step_block(job, "Verify macOS toolchain", darwin_source)
        checkout = step_block(
            job, "Checkout code with internal submodules", darwin_source
        )
        disabled_job_needle = (
            "if: github.event_name != 'push'"
            if job_name == "build-devshell"
            else "build-package:"
        )
        disabled_job_replacement = (
            "if: false"
            if job_name == "build-devshell"
            else "build-package:\n    if: false"
        )
        hostiles = (
            (
                "unavailable-cirrus-runner",
                runner,
                "runner: ghcr.io/cirruslabs/macos-runner:tahoe",
            ),
            ("weak-self-hosted-runner", runner, "runner: [self-hosted, macOS]"),
            (
                "wrong-mac-architecture",
                runner,
                "runner: [self-hosted, nix-darwin, x86_64-darwin]",
            ),
            (
                "mutating-xcode-select",
                "/usr/bin/xcode-select -p",
                "sudo xcodes select 26.3",
            ),
            (
                "bypass-mac-preflight",
                preflight,
                preflight.replace(
                    "/usr/bin/xcrun --find swift",
                    ": # Swift verification bypassed",
                    1,
                ),
            ),
            ("drop-authenticated-checkout", checkout, ""),
            (
                "disabled-darwin-job",
                disabled_job_needle,
                disabled_job_replacement,
            ),
            (
                "masked-darwin-failure",
                "runs-on: ${{ matrix.runner }}",
                "runs-on: ${{ matrix.runner }}\n    continue-on-error: true",
            ),
        )
        for name, needle, replacement in hostiles:
            require(needle in job, f"missing {job_name}/{name} mutation fixture")
            mutated_job = job.replace(needle, replacement, 1)
            mutant = original.replace(job, mutated_job, 1)
            try:
                validate_sources({NIX_CI_WORKFLOW: mutant})
            except (ContractError, ValueError):
                rejected += 1
            else:
                raise ContractError(f"source contract accepted {job_name}/{name}")

    # The Linux migrator identity gate is mandatory even though Darwin does
    # not execute it. A disappearing gate must not leave package CI green.
    mutant = original.replace(gate, "", 1)
    try:
        validate_sources({NIX_CI_WORKFLOW: mutant})
    except (ContractError, ValueError):
        rejected += 1
    else:
        raise ContractError("source contract accepted a missing Linux migrator gate")

    # Presence alone is not enough: a skipped token, checkout, setup, or
    # publisher step masks private-source work while leaving the step visible.
    # Exercise syntactically valid Actions controls in every authenticated
    # publisher job and require rejection by the specific mandatory-step guard.
    for path, job_name, publisher_name in (
        (WORKFLOW, "mocks", "Build ah"),
        (NIX_CI_WORKFLOW, "build-devshell", "Build and push devshell to Attic"),
        (NIX_CI_WORKFLOW, "build-package", "Build, push to Attic, and collect metadata"),
    ):
        original_job_workflow = read(path)
        authenticated_job = job_block(original_job_workflow, job_name, path.name)
        step_source = f"{path.name}/{job_name}"
        for step_name in (
            "Generate token for internal submodules",
            "Checkout code with internal submodules",
            "Setup Nix",
            publisher_name,
        ):
            mandatory_step = step_block(authenticated_job, step_name, step_source)
            marker = mandatory_step.splitlines()[0]
            for control in ("if: false", "continue-on-error: true"):
                hostile_step = mandatory_step.replace(
                    marker, f"{marker}\n        {control}", 1
                )
                require(
                    hostile_step != mandatory_step,
                    f"missing {step_source}/{step_name}/{control} fixture",
                )
                mutated_job = authenticated_job.replace(
                    mandatory_step, hostile_step, 1
                )
                mutant = original_job_workflow.replace(
                    authenticated_job, mutated_job, 1
                )
                control_name = "if" if control.startswith("if:") else "continue-on-error"
                require_valid_mutant_step_control(
                    mutant,
                    job_name=job_name,
                    step_name=step_name,
                    control_name=control_name,
                    expected=control_name == "continue-on-error",
                )
                try:
                    validate_sources({path: mutant})
                except ContractError as error:
                    require(
                        "must run unconditionally and propagate failure"
                        in str(error),
                        f"{step_source}/{step_name}/{control} rejected for wrong reason: {error}",
                    )
                    rejected += 1
                else:
                    raise ContractError(
                        f"source contract accepted {step_source}/{step_name}/{control}"
                    )

        publisher_step = step_block(
            authenticated_job, publisher_name, step_source
        )
        run_needle = {
            "mocks": "nix build .#agent-harbor --print-build-logs",
            "build-devshell": 'run: ./scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default"',
            "build-package": '"$MAIN_PKG"',
        }[job_name]
        require(
            run_needle in publisher_step,
            f"missing {step_source} shell-mask fixture",
        )
        hostile_publisher = publisher_step.replace(
            run_needle, f"{run_needle} || true", 1
        )
        mutated_job = authenticated_job.replace(
            publisher_step, hostile_publisher, 1
        )
        mutant = original_job_workflow.replace(
            authenticated_job, mutated_job, 1
        )
        parsed_publisher = parsed_workflow_step(
            mutant, job_name=job_name, step_name=publisher_name
        )
        require(
            isinstance(parsed_publisher.get("run"), str)
            and "|| true" in parsed_publisher["run"]
            and parsed_publisher["run"] != EXPECTED_PUBLISHER_RUNS[(path.name, job_name)],
            f"hostile shell mask did not affect {step_source}/{publisher_name}",
        )
        try:
            validate_sources({path: mutant})
        except ContractError as error:
            require(
                "publisher run must match the exact reviewed command" in str(error),
                f"{step_source} shell mask rejected for wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"source contract accepted {step_source} shell mask")

    for name, hostile_gate in (
        (
            "skip-linux-migrator-gate",
            gate.replace("if: matrix.system == 'x86_64-linux'", "if: false", 1),
        ),
        (
            "mask-linux-migrator-gate-failure",
            gate.replace(
                gate.splitlines()[0],
                f"{gate.splitlines()[0]}\n        continue-on-error: true",
                1,
            ),
        ),
    ):
        require(hostile_gate != gate, f"missing {name} fixture")
        mutant = original.replace(gate, hostile_gate, 1)
        control_name = (
            "if" if name == "skip-linux-migrator-gate" else "continue-on-error"
        )
        require_valid_mutant_step_control(
            mutant,
            job_name="build-package",
            step_name="Verify ah-migrate reproducibility",
            control_name=control_name,
            expected=control_name == "continue-on-error",
        )
        try:
            validate_sources({NIX_CI_WORKFLOW: mutant})
        except ContractError as error:
            require(
                "Linux migrator gate must use only its exact matrix condition"
                in str(error),
                f"{name} rejected for wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"source contract accepted {name}")

    masked_gate = gate.replace(
        "run: just test-ah-migrate-reproducibility",
        "run: just test-ah-migrate-reproducibility || true",
        1,
    )
    require(masked_gate != gate, "missing Linux migrator shell-mask fixture")
    mutant = original.replace(gate, masked_gate, 1)
    parsed_gate = parsed_workflow_step(
        mutant,
        job_name="build-package",
        step_name="Verify ah-migrate reproducibility",
    )
    require(
        isinstance(parsed_gate.get("run"), str)
        and "|| true" in parsed_gate["run"]
        and parsed_gate["run"] != EXPECTED_LINUX_MIGRATOR_RUN,
        "hostile shell mask did not affect the Linux migrator gate",
    )
    try:
        validate_sources({NIX_CI_WORKFLOW: mutant})
    except ContractError as error:
        require(
            "Linux migrator run must match the exact reviewed command" in str(error),
            f"Linux migrator shell mask rejected for wrong reason: {error}",
        )
        rejected += 1
    else:
        raise ContractError("source contract accepted a masked Linux migrator command")

    # Reviewer counterexamples demonstrated that a narrow `|| true` blacklist
    # misses valid success tails. Keep the four real release commands frozen
    # instead: any altered parsed run, including conditional or set +e masks,
    # requires a deliberate reviewed oracle update.
    cloud_job = job_block(read(WORKFLOW), "mocks", WORKFLOW.name)
    cloud_step = step_block(cloud_job, "Build ah", f"{WORKFLOW.name}/mocks")
    devshell_job = job_block(original, "build-devshell", NIX_CI_WORKFLOW.name)
    devshell_step = step_block(
        devshell_job,
        "Build and push devshell to Attic",
        f"{NIX_CI_WORKFLOW.name}/build-devshell",
    )
    package_line = '            "$MAIN_PKG"'
    agents_line = '            ".#packages.${{ matrix.system }}.ah-agents"'
    conditional_package = publisher.replace(
        "          ./scripts/nix-pkg-build.sh metadata",
        "          if ./scripts/nix-pkg-build.sh metadata",
        1,
    ).replace(
        package_line,
        '            "$MAIN_PKG"; then\n'
        "            :\n"
        "          else\n"
        "            exit 0\n"
        "          fi",
        1,
    )
    set_plus_e_package = publisher.replace(
        "          ./scripts/nix-pkg-build.sh metadata",
        "          set +e\n          ./scripts/nix-pkg-build.sh metadata",
        1,
    ).replace(package_line, '            "$MAIN_PKG"; exit 0', 1)
    run_mask_cases = (
        (
            "package-exit-zero-on-failure",
            NIX_CI_WORKFLOW,
            "build-package",
            "Build, push to Attic, and collect metadata",
            publisher,
            publisher.replace(package_line, f"{package_line} || exit 0", 1),
            "|| exit 0",
            "nix-pkg-build.sh metadata",
        ),
        (
            "package-echo-recovered-on-failure",
            NIX_CI_WORKFLOW,
            "build-package",
            "Build, push to Attic, and collect metadata",
            publisher,
            publisher.replace(package_line, f"{package_line} || echo recovered", 1),
            "|| echo recovered",
            "nix-pkg-build.sh metadata",
        ),
        (
            "agents-echo-recovered-on-failure",
            NIX_CI_WORKFLOW,
            "build-package",
            "Build, push to Attic, and collect metadata",
            publisher,
            publisher.replace(agents_line, f"{agents_line} || echo recovered", 1),
            "|| echo recovered",
            ".ah-agents",
        ),
        (
            "package-disable-errexit-and-exit-zero",
            NIX_CI_WORKFLOW,
            "build-package",
            "Build, push to Attic, and collect metadata",
            publisher,
            set_plus_e_package,
            "set +e",
            "nix-pkg-build.sh metadata",
        ),
        (
            "package-if-else-exit-zero",
            NIX_CI_WORKFLOW,
            "build-package",
            "Build, push to Attic, and collect metadata",
            publisher,
            conditional_package,
            "else\n  exit 0",
            "nix-pkg-build.sh metadata",
        ),
        (
            "gate-exit-zero-on-failure",
            NIX_CI_WORKFLOW,
            "build-package",
            "Verify ah-migrate reproducibility",
            gate,
            gate.replace(
                "run: just test-ah-migrate-reproducibility",
                "run: just test-ah-migrate-reproducibility || exit 0",
                1,
            ),
            "|| exit 0",
            "just test-ah-migrate-reproducibility",
        ),
        (
            "gate-echo-recovered-on-failure",
            NIX_CI_WORKFLOW,
            "build-package",
            "Verify ah-migrate reproducibility",
            gate,
            gate.replace(
                "run: just test-ah-migrate-reproducibility",
                "run: just test-ah-migrate-reproducibility || echo recovered",
                1,
            ),
            "|| echo recovered",
            "just test-ah-migrate-reproducibility",
        ),
        (
            "gate-disable-errexit-and-exit-zero",
            NIX_CI_WORKFLOW,
            "build-package",
            "Verify ah-migrate reproducibility",
            gate,
            gate.replace(
                "run: just test-ah-migrate-reproducibility",
                "run: |\n"
                "          set +e\n"
                "          just test-ah-migrate-reproducibility\n"
                "          exit 0",
                1,
            ),
            "set +e",
            "just test-ah-migrate-reproducibility",
        ),
        (
            "devshell-exit-zero-on-failure",
            NIX_CI_WORKFLOW,
            "build-devshell",
            "Build and push devshell to Attic",
            devshell_step,
            devshell_step.replace(
                'run: ./scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default"',
                'run: ./scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default" || exit 0',
                1,
            ),
            "|| exit 0",
            "nix-pkg-build.sh build",
        ),
        (
            "cloud-mock-echo-recovered-on-failure",
            WORKFLOW,
            "mocks",
            "Build ah",
            cloud_step,
            cloud_step.replace(
                "nix build .#agent-harbor --print-build-logs",
                "nix build .#agent-harbor --print-build-logs || echo recovered",
                1,
            ),
            "|| echo recovered",
            "nix build .#agent-harbor",
        ),
    )
    for name, path, job_name, step_name, original_step, mutated_step, mask, command in run_mask_cases:
        require(mutated_step != original_step, f"missing {name} mutation fixture")
        original_workflow = read(path)
        source_job = job_block(original_workflow, job_name, path.name)
        require(original_step in source_job, f"missing {name} source step")
        mutant_job = source_job.replace(original_step, mutated_step, 1)
        mutant = original_workflow.replace(source_job, mutant_job, 1)
        run_source = parsed_workflow_step(
            mutant, job_name=job_name, step_name=step_name
        ).get("run")
        expected_run = (
            EXPECTED_LINUX_MIGRATOR_RUN
            if step_name == "Verify ah-migrate reproducibility"
            else EXPECTED_PUBLISHER_RUNS[(path.name, job_name)]
        )
        require(
            isinstance(run_source, str)
            and run_source != expected_run
            and mask in run_source
            and command in run_source,
            f"{name} is not a valid parsed run mutation of the critical command",
        )
        try:
            validate_sources({path: mutant})
        except ContractError as error:
            expected_reason = (
                "Linux migrator run must match the exact reviewed command"
                if step_name == "Verify ah-migrate reproducibility"
                else "publisher run must match the exact reviewed command"
            )
            require(
                expected_reason in str(error),
                f"{name} rejected for wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"source contract accepted {name}")

    # Comments containing a former `uses` substring must not make a different
    # effective Action acceptable. Likewise a named publisher/gate with `uses`
    # instead of `run` must not count as executing the frozen command.
    for path, job_name, publisher_name in (
        (WORKFLOW, "mocks", "Build ah"),
        (NIX_CI_WORKFLOW, "build-devshell", "Build and push devshell to Attic"),
        (NIX_CI_WORKFLOW, "build-package", "Build, push to Attic, and collect metadata"),
    ):
        original_workflow = read(path)
        source_job = job_block(original_workflow, job_name, path.name)
        for step_name, expected_action, alternate_action in (
            (
                "Generate token for internal submodules",
                "actions/create-github-app-token@v3",
                "actions/create-github-app-token@v2",
            ),
            (
                "Checkout code with internal submodules",
                "actions/checkout@v5",
                "actions/checkout@v4",
            ),
            (
                "Setup Nix",
                "metacraft-labs/devops-modules/.github/setup-nix@dev",
                "metacraft-labs/devops-modules/.github/setup-nix@main",
            ),
        ):
            source_step = step_block(source_job, step_name, f"{path.name}/{job_name}")
            expected_key = f"uses: {expected_action}"
            require(expected_key in source_step, f"missing {job_name}/{step_name} action fixture")
            alternate_key = f"uses: {alternate_action}"
            hostile_step = source_step.replace(
                expected_key, f"{alternate_key}\n        # {expected_key}", 1
            )
            mutant_job = source_job.replace(source_step, hostile_step, 1)
            mutant = original_workflow.replace(source_job, mutant_job, 1)
            effective_step = parsed_workflow_step(
                mutant, job_name=job_name, step_name=step_name
            )
            require(
                effective_step.get("uses") == alternate_action,
                f"{job_name}/{step_name} did not parse as the alternate action",
            )
            try:
                validate_sources({path: mutant})
            except ContractError as error:
                require(
                    "mandatory action must have exactly one reviewed step-level uses key"
                    in str(error),
                    f"{job_name}/{step_name} alternate action rejected for wrong reason: {error}",
                )
                rejected += 1
            else:
                raise ContractError(f"source contract accepted {job_name}/{step_name} alternate action")

        for step_name in (
            (publisher_name, "Verify ah-migrate reproducibility")
            if job_name == "build-package"
            else (publisher_name,)
        ):
            source_step = step_block(source_job, step_name, f"{path.name}/{job_name}")
            run_keys = step_property_lines(source_step, "run")
            require(len(run_keys) == 1, f"missing {job_name}/{step_name} run fixture")
            source_lines = source_step.splitlines()
            run_start = next(
                index
                for index, line in enumerate(source_lines)
                if indentation(line) == 8 and line.strip() == run_keys[0]
            )
            hostile_step = "\n".join(
                source_lines[:run_start] + ["        uses: actions/checkout@v5"]
            )
            mutant_job = source_job.replace(source_step, hostile_step, 1)
            mutant = original_workflow.replace(source_job, mutant_job, 1)
            effective_step = parsed_workflow_step(
                mutant, job_name=job_name, step_name=step_name
            )
            require(
                effective_step.get("uses") == "actions/checkout@v5"
                and "run" not in effective_step,
                f"{job_name}/{step_name} did not parse as a non-command action",
            )
            try:
                validate_sources({path: mutant})
            except ContractError as error:
                expected_reason = (
                    "Linux migrator gate must have exactly one step-level run key"
                    if step_name == "Verify ah-migrate reproducibility"
                    else "mandatory publisher must have exactly one step-level run key"
                )
                require(
                    expected_reason in str(error),
                    f"{job_name}/{step_name} non-command action rejected for wrong reason: {error}",
                )
                rejected += 1
            else:
                raise ContractError(f"source contract accepted {job_name}/{step_name} non-command action")
    return rejected


def assert_lint_private_source_mutations_rejected() -> int:
    """Reject fail-open edits to the required lint private-source graph."""

    original = read(CI_WORKFLOW)
    job = job_block(original, "lint", "ci.yml")
    names = (
        "Generate token for internal submodules",
        "Checkout code with internal submodules",
        "Setup Nix",
        "Verify ephemeral Nix fetch token confinement",
        "Verify executable Nix flake outputs",
    )
    blocks = {name: step_block(job, name, "ci.yml/lint") for name in names}
    cases: list[tuple[str, str]] = []

    def append_step_mutant(name: str, old: str, new: str, label: str) -> None:
        block = blocks[name]
        require(block.count(old) == 1, f"{label}: missing source fixture")
        mutated_job = job.replace(block, block.replace(old, new, 1), 1)
        cases.append((label, original.replace(job, mutated_job, 1)))

    for name in names:
        block = blocks[name]
        cases.append((f"remove-{name}", original.replace(job, job.replace(block, "", 1), 1)))
        marker = f"- name: {name}"
        for control, value in (("if", "false"), ("continue-on-error", "true")):
            append_step_mutant(
                name,
                marker,
                f"{marker}\n        {control}: {value}",
                f"{name}-{control}",
            )

    append_step_mutant(
        names[0], "permission-contents: read", "permission-contents: write", "token-write"
    )
    append_step_mutant(
        names[0],
        "permission-contents: read",
        "permission-contents: read\n          permission-issues: write",
        "token-extra-permission",
    )
    append_step_mutant(
        names[0],
        "uses: actions/create-github-app-token@v3",
        "uses: actions/create-github-app-token@v2\n        # uses: actions/create-github-app-token@v3",
        "token-wrong-effective-action",
    )
    append_step_mutant(
        names[1], "submodules: recursive", "submodules: false", "nonrecursive-checkout"
    )
    append_step_mutant(
        names[1],
        "persist-credentials: false",
        "persist-credentials: true",
        "persistent-checkout-token",
    )
    append_step_mutant(
        names[1],
        "uses: actions/checkout@v5",
        "uses: actions/checkout@v4\n        # uses: actions/checkout@v5",
        "checkout-wrong-effective-action",
    )
    append_step_mutant(
        names[2],
        "NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}",
        "NIX_CONFIG: ''",
        "devshell-private-fetch-unauthorized",
    )
    append_step_mutant(
        names[2],
        "devshell: default",
        "devshell: default\n          nix-github-token: ${{ steps.submodule-token.outputs.token }}",
        "persist-token-in-nix-conf",
    )
    append_step_mutant(
        names[2],
        "uses: metacraft-labs/devops-modules/.github/setup-nix@dev",
        "uses: metacraft-labs/devops-modules/.github/setup-nix@main\n"
        "        # uses: metacraft-labs/devops-modules/.github/setup-nix@dev",
        "setup-wrong-effective-action",
    )
    append_step_mutant(
        names[2],
        "uses: metacraft-labs/devops-modules/.github/setup-nix@dev\n        with:",
        "uses: metacraft-labs/devops-modules/.github/setup-nix@dev\n"
        "        # detached input mapping\n        with:",
        "setup-nonadjacent-with-comment",
    )
    cases.append((
        "setup-env-before-with",
        original.replace(
            job,
            job.replace(blocks[names[2]], setup_env_before_with_mutant(blocks[names[2]]), 1),
            1,
        ),
    ))
    append_step_mutant(
        names[3],
        'exit 1',
        'exit 0',
        "confinement-exit-zero-bypass",
    )
    append_step_mutant(
        names[3],
        'if [[ -n "${NIX_CONFIG:-}" ]]; then',
        'if [[ -z "${NIX_CONFIG:-}" ]]; then',
        "confinement-inverted-guard",
    )
    append_step_mutant(
        names[4],
        "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
        "AH_PLATFORM_DIR: /tmp/stale-platform",
        "derivation-wrong-checkout",
    )
    append_step_mutant(
        names[4],
        "run: just test-nix-flake-output-contract",
        "run: just test-nix-flake-output-contract || exit 0",
        "derivation-exit-zero-mask",
    )
    append_step_mutant(
        names[4],
        "run: just test-nix-flake-output-contract",
        "run: just test-nix-flake-output-contract || echo recovered",
        "derivation-echo-mask",
    )
    append_step_mutant(
        names[4],
        "run: just test-nix-flake-output-contract",
        "uses: actions/checkout@v5\n        # run: just test-nix-flake-output-contract",
        "derivation-noncommand-action",
    )
    cases.append(("conditional-lint-job", original.replace("  lint:\n", "  lint:\n    if: false\n", 1)))
    cases.append(
        ("masked-lint-job", original.replace("  lint:\n", "  lint:\n    continue-on-error: true\n", 1))
    )
    cases.append(
        (
            "job-level-private-token-leak",
            original.replace(
                "  lint:\n",
                "  lint:\n    env:\n      NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}\n",
                1,
            ),
        )
    )
    append_step_mutant(
        names[4],
        "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
        "AH_PLATFORM_DIR: ${{ github.workspace }}/platform\n          NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}",
        "derivation-step-private-token-leak",
    )

    rejected = 0
    for label, mutant in cases:
        require(mutant != original, f"{label}: hostile mutation did not change CI")
        try:
            require(
                isinstance(yaml.safe_load(mutant), dict),
                f"{label}: hostile workflow is not YAML-valid",
            )
            validate_sources({CI_WORKFLOW: mutant})
        except ContractError as error:
            require(
                "ci.yml/lint private source" in str(error),
                f"{label}: hostile mutation rejected for the wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"lint private-source contract accepted {label}")
    return rejected


def assert_lint_failure_artifact_mutations_rejected() -> int:
    """Reject effective-YAML edits that lose or broaden failed-gate evidence."""

    original = read(CI_WORKFLOW)
    job = job_block(original, "lint", "ci.yml")
    gate = step_block(job, "Verify executable Nix flake outputs", "ci.yml/lint")
    artifact = step_block(job, "Upload failed Nix flake-output contract log", "ci.yml/lint")
    condition = "${{ failure() && steps.flake_output_contract.conclusion == 'failure' }}"
    path = LINT_LOG_GLOB
    cases: list[tuple[str, str]] = []

    def mutate_artifact(label: str, old: str, new: str) -> None:
        require(artifact.count(old) == 1, f"{label}: source fixture must be unique")
        changed = job.replace(artifact, artifact.replace(old, new, 1), 1)
        cases.append((label, original.replace(job, changed, 1)))

    def mutate_gate(label: str, old: str, new: str) -> None:
        require(gate.count(old) == 1, f"{label}: gate fixture must be unique")
        changed = job.replace(gate, gate.replace(old, new, 1), 1)
        cases.append((label, original.replace(job, changed, 1)))

    cases.append(("missing-upload", original.replace(job, job.replace(artifact, "", 1), 1)))
    placeholder = "__HOSTILE_ARTIFACT_REORDER__"
    reordered = job.replace(gate, placeholder, 1).replace(artifact, gate, 1).replace(placeholder, artifact, 1)
    cases.append(("upload-before-gate", original.replace(job, reordered, 1)))
    interposed = job.replace(
        artifact, "      - name: Interposed step\n        run: echo no-op\n\n" + artifact, 1
    )
    cases.append(("upload-not-immediately-after-gate", original.replace(job, interposed, 1)))

    mutate_gate("gate-id-removed", "        id: flake_output_contract\n", "")
    mutate_gate("gate-id-moved", "id: flake_output_contract", "id: different_gate")
    mutate_gate("gate-failure-masked", "run: just test-nix-flake-output-contract", "run: just test-nix-flake-output-contract || true")
    mutate_gate("gate-continue-on-error", "id: flake_output_contract", "id: flake_output_contract\n        continue-on-error: true")
    mutate_gate("gate-log-dir-missing", f"          AH_TEST_LOG_DIR: {LINT_LOG_DIR}\n", "")
    for label, replacement in (
        ("gate-log-dir-persistent-workspace", "${{ github.workspace }}/.result/test-logs"),
        ("gate-log-dir-broad-runner-temp", "${{ runner.temp }}"),
        ("gate-log-dir-no-run-id", "${{ runner.temp }}/nix-flake-output-contract-${{ github.run_attempt }}"),
        ("gate-log-dir-no-attempt", "${{ runner.temp }}/nix-flake-output-contract-${{ github.run_id }}"),
        ("gate-log-dir-sibling-attempt", LINT_LOG_DIR + "-prior"),
    ):
        mutate_gate(label, f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}", f"AH_TEST_LOG_DIR: {replacement}")
    mutate_gate(
        "gate-log-dir-duplicate-effective",
        f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}",
        f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}\n          AH_TEST_LOG_DIR: ${{{{ runner.temp }}}}",
    )
    mutate_gate(
        "gate-log-dir-duplicate-identical",
        f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}",
        f"AH_TEST_LOG_DIR: {LINT_LOG_DIR}\n          AH_TEST_LOG_DIR: {LINT_LOG_DIR}",
    )

    mutate_artifact("missing-failure-condition", f"        if: {condition}\n", "")
    for label, replacement in (
        ("upload-skipped", "false"),
        ("upload-success-only", "${{ success() }}"),
        ("upload-any-failure", "${{ failure() }}"),
        ("upload-always", "${{ always() }}"),
        ("upload-other-step", "${{ failure() && steps.submodule-token.conclusion == 'failure' }}"),
        ("upload-outcome-snapshot", "${{ failure() && steps.flake_output_contract.outcome == 'failure' }}"),
        ("upload-or-any-failure", "${{ failure() || steps.flake_output_contract.conclusion == 'failure' }}"),
        ("upload-cancelled-too", "${{ always() && steps.flake_output_contract.conclusion == 'failure' }}"),
    ):
        mutate_artifact(label, f"if: {condition}", f"if: {replacement}")
    mutate_artifact("duplicate-effective-if", f"if: {condition}", f"if: {condition}\n        if: ${{{{ always() }}}}")
    mutate_artifact("upload-continue-on-error", "uses: actions/upload-artifact@v4", "continue-on-error: true\n        uses: actions/upload-artifact@v4")

    mutate_artifact("wrong-upload-action", "uses: actions/upload-artifact@v4", "uses: actions/upload-artifact@v3")
    mutate_artifact(
        "comment-decoy-action",
        "uses: actions/upload-artifact@v4",
        "uses: actions/checkout@v5\n        # uses: actions/upload-artifact@v4",
    )
    mutate_artifact("duplicate-effective-action", "uses: actions/upload-artifact@v4", "uses: actions/upload-artifact@v4\n        uses: actions/checkout@v5")
    mutate_artifact("upload-run-instead", "uses: actions/upload-artifact@v4", "run: echo fake-upload")

    for label, replacement in (
        ("upload-broad-test-logs", ".result/test-logs/"),
        ("upload-entire-hidden-result", ".result/"),
        ("upload-global-log-glob", "'**/*.log'"),
        ("upload-wrong-log", ".result/test-logs/cargo-registry-contract.*.log"),
        ("upload-runner-temp-broad", "${{ runner.temp }}/"),
        ("upload-runner-temp-all-attempts", "'${{ runner.temp }}/nix-flake-output-contract-*/nix-flake-output-contract.*.log'"),
        ("upload-runner-temp-no-run-id", "${{ runner.temp }}/nix-flake-output-contract-${{ github.run_attempt }}/nix-flake-output-contract.*.log"),
        ("upload-runner-temp-no-attempt", "${{ runner.temp }}/nix-flake-output-contract-${{ github.run_id }}/nix-flake-output-contract.*.log"),
        ("upload-sibling-attempt", "${{ runner.temp }}/nix-flake-output-contract-${{ github.run_id }}-1/nix-flake-output-contract.*.log"),
        ("upload-explicit-sibling", f"|\n            {LINT_LOG_GLOB}\n            ${{{{ runner.temp }}}}/nix-flake-output-contract-${{{{ github.run_id }}}}-1/nix-flake-output-contract.*.log"),
    ):
        mutate_artifact(label, f"path: {path}", f"path: {replacement}")
    mutate_artifact("duplicate-effective-path", f"path: {path}", f"path: {path}\n          path: .result/")
    mutate_artifact("duplicate-identical-path", f"path: {path}", f"path: {path}\n          path: {path}")
    for label, replacement in (
        ("missing-log-fail-warn", "warn"),
        ("missing-log-fail-ignore", "ignore"),
    ):
        mutate_artifact(label, "if-no-files-found: error", f"if-no-files-found: {replacement}")
    mutate_artifact("missing-log-policy", "          if-no-files-found: error\n", "")
    mutate_artifact("duplicate-identical-missing-policy", "if-no-files-found: error", "if-no-files-found: error\n          if-no-files-found: error")
    mutate_artifact("broaden-hidden-file-upload", "if-no-files-found: error", "if-no-files-found: error\n          include-hidden-files: true")
    mutate_artifact("fixed-artifact-name", "nix-flake-output-failure-${{ github.run_id }}-${{ github.run_attempt }}", "nix-flake-output-failure")
    mutate_artifact(
        "rerun-name-collision",
        "name: nix-flake-output-failure-${{ github.run_id }}-${{ github.run_attempt }}",
        "name: nix-flake-output-failure-${{ github.run_id }}",
    )
    mutate_artifact("loader-path-inherited", "LD_LIBRARY_PATH: ''", "LD_LIBRARY_PATH: /nix/store/unsafe/lib")
    mutate_artifact("duplicate-identical-loader-key", "LD_LIBRARY_PATH: ''", "LD_LIBRARY_PATH: ''\n          LD_LIBRARY_PATH: ''")
    mutate_artifact("loader-cleanup-removed", "        env:\n          LD_LIBRARY_PATH: ''\n", "")
    mutate_artifact("upload-private-token", "LD_LIBRARY_PATH: ''", "LD_LIBRARY_PATH: ''\n          NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}")
    mutate_artifact("extra-upload-shell", "uses: actions/upload-artifact@v4", "uses: actions/upload-artifact@v4\n        shell: bash")

    rejected = 0
    for label, mutant in cases:
        require(mutant != original, f"{label}: hostile workflow did not change")
        require(isinstance(yaml.safe_load(mutant), dict), f"{label}: hostile workflow must remain YAML-valid")
        try:
            if label.startswith("gate-"):
                validate_lint_private_source(mutant)
            validate_lint_failure_artifact(mutant)
        except ContractError as error:
            require(
                "ci.yml/lint" in str(error),
                f"{label}: hostile workflow rejected for the wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"lint artifact contract accepted hostile effective workflow: {label}")
    return rejected


def assert_lint_failure_log_runtime() -> int:
    """Prove a failed run attempt excludes persistent and prior-attempt logs."""

    with tempfile.TemporaryDirectory(prefix="ah-lint-failure-log-") as raw_tmp:
        tmp = Path(raw_tmp)
        fake_bin = tmp / "bin"
        runner_temp = tmp / "runner-temp"
        run_id = "35000000000"
        attempt = "2"

        def render_expression(template: str, *, run_attempt: str = attempt) -> Path:
            return Path(
                template.replace("${{ runner.temp }}", str(runner_temp))
                .replace("${{ github.run_id }}", run_id)
                .replace("${{ github.run_attempt }}", run_attempt)
            )

        workflow = read(CI_WORKFLOW)
        gate = parsed_workflow_step(
            workflow, job_name="lint", step_name="Verify executable Nix flake outputs"
        )
        artifact = parsed_workflow_step(
            workflow, job_name="lint", step_name="Upload failed Nix flake-output contract log"
        )
        log_dir = render_expression(gate["env"]["AH_TEST_LOG_DIR"])
        artifact_path = render_expression(artifact["with"]["path"])
        prior_dir = render_expression(gate["env"]["AH_TEST_LOG_DIR"], run_attempt="1")
        persistent_dir = tmp / "workspace" / ".result" / "test-logs"
        persistent_dir.mkdir(parents=True)
        prior_dir.mkdir(parents=True)
        historical = persistent_dir / "nix-flake-output-contract.historical.log"
        zero_byte = persistent_dir / "nix-flake-output-contract.zero.log"
        sibling = prior_dir / "nix-flake-output-contract.prior-attempt.log"
        historical.write_text("stale workspace log: never upload\n", encoding="utf-8")
        zero_byte.write_bytes(b"")
        sibling.write_text("stale prior-attempt log: never upload\n", encoding="utf-8")
        stale_contents = {path: path.read_bytes() for path in (historical, zero_byte, sibling)}
        require(not log_dir.exists(), "fixture's current run-attempt log directory was not fresh")
        write_executable(
            fake_bin / "python3",
            "#!/bin/sh\nprintf 'fixture: flake-output source check failed\\n'\nexit 17\n",
        )
        env = clean_env({
            "PATH": f"{fake_bin}:{os.environ.get('PATH', '/usr/bin:/bin')}",
            "AH_TEST_LOG_DIR": str(log_dir),
        })
        result = run(["bash", str(NIX_FLAKE_WRAPPER)], env=env)
        logs = list(log_dir.glob("nix-flake-output-contract.*.log"))
        selected = list(artifact_path.parent.glob(artifact_path.name))
        require(
            result.returncode == 1
            and result.stdout == ""
            and len(logs) == 1
            and artifact_path.parent == log_dir
            and selected == logs
            and logs[0].read_text(encoding="utf-8") == "fixture: flake-output source check failed\n"
            and str(logs[0]) in result.stderr
            and f"({logs[0].stat().st_size} bytes)" in result.stderr,
            f"failed wrapper did not isolate this attempt's one complete log and preserve gate failure: {result.stderr}",
        )
        require(
            all(path.read_bytes() == contents and path not in selected for path, contents in stale_contents.items()),
            "failed artifact selection touched or included a stale workspace/prior-attempt log",
        )
    return 1


def assert_lint_token_confinement_runtime() -> int:
    """Execute the actual guard with and without a leaked setup token."""

    source = parsed_workflow_step(
        read(CI_WORKFLOW),
        job_name="lint",
        step_name="Verify ephemeral Nix fetch token confinement",
    )["run"]
    env = clean_env()
    clean = run(["bash", "-euo", "pipefail", "-c", source], env=env)
    require(clean.returncode == 0 and clean.stdout == "" and clean.stderr == "",
            "clean lint guard failed without a setup token")

    sentinel = "AH_PRIVATE_TOKEN_SENTINEL_NOT_A_CREDENTIAL"
    env["NIX_CONFIG"] = f"access-tokens = github.com={sentinel}"
    leaked = run(["bash", "-euo", "pipefail", "-c", source], env=env)
    require(
        leaked.returncode == 1
        and leaked.stdout == ""
        and leaked.stderr.strip() == "Private-source Nix token escaped setup"
        and sentinel not in leaked.stderr,
        "lint guard accepted or printed a leaked setup token",
    )
    return 2


def assert_nix_setup_token_confinement_mutants() -> int:
    """Exercise cold private-input auth and post-setup scope in both publishers."""

    original = read(NIX_CI_WORKFLOW)
    cases: list[tuple[str, str, str]] = []
    for job_name in ("build-devshell", "build-package"):
        job = job_block(original, job_name, "nix-ci.yml")
        token = step_block(job, "Generate token for internal submodules", job_name)
        setup = step_block(job, "Setup Nix", job_name)
        guard = step_block(job, "Verify ephemeral Nix fetch token confinement", job_name)
        publisher_name = (
            "Build and push devshell to Attic"
            if job_name == "build-devshell"
            else "Build, push to Attic, and collect metadata"
        )
        publisher = step_block(job, publisher_name, job_name)

        def add_step_case(label: str, block: str, needle: str, replacement: str) -> None:
            require(block.count(needle) == 1, f"{job_name}/{label}: missing source fixture")
            changed_job = job.replace(block, block.replace(needle, replacement, 1), 1)
            cases.append((job_name, label, original.replace(job, changed_job, 1)))

        cases.append(
            (job_name, "remove-setup-token", original.replace(job, job.replace(
                "          NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}\n",
                "", 1,
            ), 1))
        )
        add_step_case(
            "empty-setup-token", setup,
            "NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}",
            "NIX_CONFIG: ''",
        )
        add_step_case(
            "nonadjacent-with-comment", setup,
            "uses: metacraft-labs/devops-modules/.github/setup-nix@dev\n        with:",
            "uses: metacraft-labs/devops-modules/.github/setup-nix@dev\n"
            "        # detached input mapping\n        with:",
        )
        cases.append((
            job_name,
            "env-before-with",
            original.replace(
                job,
                job.replace(setup, setup_env_before_with_mutant(setup), 1),
                1,
            ),
        ))
        add_step_case(
            "persist-token-in-nix-conf", setup, "devshell: default",
            "devshell: default\n          nix-github-token: ${{ steps.submodule-token.outputs.token }}",
        )
        for step_name, block in (("Setup Nix", setup), ("Verify ephemeral Nix fetch token confinement", guard)):
            marker = f"- name: {step_name}"
            for control, value in (("if", "false"), ("continue-on-error", "true")):
                add_step_case(
                    f"{step_name}-{control}", block, marker,
                    f"{marker}\n        {control}: {value}",
                )
        cases.append((job_name, "remove-confinement", original.replace(job, job.replace(guard, "", 1), 1)))
        add_step_case("invert-confinement", guard,
                      'if [[ -n "${NIX_CONFIG:-}" ]]; then',
                      'if [[ -z "${NIX_CONFIG:-}" ]]; then')
        add_step_case("mask-confinement", guard, "exit 1", "exit 0")
        add_step_case("token-write", token, "permission-contents: read", "permission-contents: write")
        add_step_case("extra-token-permission", token,
                      "permission-contents: read",
                      "permission-contents: read\n          permission-issues: write")
        add_step_case(
            "token-in-publisher", publisher,
            "AH_PLATFORM_DIR: ${{ github.workspace }}/platform",
            "AH_PLATFORM_DIR: ${{ github.workspace }}/platform\n"
            "          NIX_CONFIG: access-tokens = github.com=${{ steps.submodule-token.outputs.token }}",
        )
        cases.append(
            (job_name, "job-level-token", original.replace(
                f"  {job_name}:\n",
                f"  {job_name}:\n    env:\n      NIX_CONFIG: access-tokens = github.com=${{{{ steps.submodule-token.outputs.token }}}}\n",
                1,
            ))
        )

    rejected = 0
    for job_name, label, mutant in cases:
        require(mutant != original, f"{job_name}/{label}: hostile case changed nothing")
        require(
            isinstance(yaml.safe_load(mutant), dict),
            f"{job_name}/{label}: hostile workflow is not YAML-valid",
        )
        try:
            validate_sources({NIX_CI_WORKFLOW: mutant})
        except ContractError as error:
            require(
                f"nix-ci.yml/{job_name}" in str(error),
                f"{job_name}/{label}: rejected for the wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"Nix setup token contract accepted {job_name}/{label}")
    return rejected


def assert_nix_setup_token_confinement_runtime() -> int:
    """Execute both actual Nix publisher guards without exposing the token."""

    workflow = read(NIX_CI_WORKFLOW)
    cases = 0
    for job_name in ("build-devshell", "build-package"):
        source = parsed_workflow_step(
            workflow, job_name=job_name,
            step_name="Verify ephemeral Nix fetch token confinement",
        )["run"]
        env = clean_env()
        clean = run(["bash", "-euo", "pipefail", "-c", source], env=env)
        require(clean.returncode == 0 and clean.stdout == "" and clean.stderr == "",
                f"{job_name} rejected a clean post-setup environment")
        cases += 1
        sentinel = "AH_PRIVATE_NIX_TOKEN_SENTINEL_NOT_A_CREDENTIAL"
        leaked = run(
            ["bash", "-euo", "pipefail", "-c", source],
            env={**env, "NIX_CONFIG": f"access-tokens = github.com={sentinel}"},
        )
        require(
            leaked.returncode == 1
            and leaked.stdout == ""
            and leaked.stderr.strip() == "Private-source Nix token escaped setup"
            and sentinel not in leaked.stderr,
            f"{job_name} guard masked or printed a leaked setup token",
        )
        cases += 1
    return cases


def reviewed_platform_bypass_mutants(original: str) -> tuple[tuple[str, str], ...]:
    """Executable reviewer regressions that preserve the old ordered snippets."""

    fixtures = (
        (
            "early-checkout-return",
            '  checkout_status="$(git -C "$platform_dir" status --porcelain --untracked-files=normal 2>/dev/null)" || {',
            '  AH_PLATFORM_OVERRIDE_REF="git+file:${platform_dir}?rev=${checkout_head}&shallow=1"\n'
            '  return 0\n'
            '  checkout_status="$(git -C "$platform_dir" status --porcelain --untracked-files=normal 2>/dev/null)" || {',
        ),
        (
            "conditional-source-skip",
            '  ah_platform_source_ref || return 66',
            '  AH_PLATFORM_OVERRIDE_REF="git+file:${AH_PLATFORM_DIR}?rev=$(git -C "$AH_PLATFORM_DIR" rev-parse HEAD)&shallow=1"\n'
            '  if [[ "${AH_TEST_SKIP_PLATFORM_SOURCE:-0}" != "1" ]]; then\n'
            '    ah_platform_source_ref || return 66\n'
            '  fi',
        ),
        (
            "masked-unreachable-source-check",
            '  ah_platform_source_ref || return 66',
            '  if false; then\n'
            '    ah_platform_source_ref || return 66\n'
            '  fi\n'
            '  ah_platform_source_ref || true\n'
            '  AH_PLATFORM_OVERRIDE_REF="git+file:${AH_PLATFORM_DIR}?rev=$(git -C "$AH_PLATFORM_DIR" rev-parse HEAD)&shallow=1"',
        ),
        (
            "second-moving-override-after-NAR",
            '  AH_PLATFORM_OVERRIDE_REF="git+file:${platform_dir}?rev=${gitlink}&shallow=1"',
            '  AH_PLATFORM_OVERRIDE_REF="git+file:${platform_dir}?rev=${gitlink}&shallow=1"\n'
            '  AH_PLATFORM_OVERRIDE_REF="git+file:${platform_dir}?rev=$(git -C "$platform_dir" rev-parse HEAD)&shallow=1"',
        ),
        (
            "early-unreviewed-publisher",
            '  ah_platform_source_ref || return 66',
            '  if [[ "${AH_TEST_SKIP_PLATFORM_SOURCE:-0}" == "1" ]]; then\n'
            '    command nix "$@" --override-input platform "git+file:${AH_PLATFORM_DIR}?rev=$(git -C "$AH_PLATFORM_DIR" rev-parse HEAD)&shallow=1"\n'
            '    return\n'
            '  fi\n'
            '  ah_platform_source_ref || return 66',
        ),
    )
    mutants = []
    for label, needle, replacement in fixtures:
        require(original.count(needle) == 1, f"{label}: missing exact reviewer fixture")
        mutants.append((label, original.replace(needle, replacement, 1)))
    return tuple(mutants)


def assert_exact_platform_shim_mutations_rejected() -> int:
    """Reject path fallback, stale source, unclean Git, and masked NAR checks."""

    original = read(OVERRIDE_SHIM)
    cases = (
        (
            "path-fallback",
            'AH_PLATFORM_OVERRIDE_REF="git+file:${platform_dir}?rev=${gitlink}&shallow=1"',
            'AH_PLATFORM_OVERRIDE_REF="path:${platform_dir}"',
        ),
        (
            "stale-override-revision",
            'rev=${gitlink}&shallow=1',
            'rev=${checkout_head}&shallow=1',
        ),
        (
            "read-gitlink-from-checkout",
            'git -C "$repo_root" rev-parse HEAD:platform',
            'git -C "$platform_dir" rev-parse HEAD',
        ),
        (
            "weaken-gitlink-lock-binding",
            '"$gitlink" != "$lock_rev"',
            '"${gitlink:-}" != "$lock_rev"',
        ),
        (
            "ignore-untracked-dirt",
            'status --porcelain --untracked-files=normal',
            'status --porcelain --untracked-files=no',
        ),
        (
            "skip-dirty-check",
            ' || -n "$checkout_status"',
            '',
        ),
        (
            "mask-gitlink-error",
            "ah_platform_source_error 'missing committed platform gitlink'\n    return 66",
            "ah_platform_source_error 'missing committed platform gitlink'\n    return 0",
        ),
        (
            "mask-nix-metadata-error",
            "ah_platform_source_error 'cannot authenticate local platform Git NAR'\n    return 66",
            "ah_platform_source_error 'cannot authenticate local platform Git NAR'\n    return 0",
        ),
        (
            "mask-jq-nar-parse-error",
            "ah_platform_source_error 'missing authenticated local platform NAR'\n    return 66",
            "ah_platform_source_error 'missing authenticated local platform NAR'\n    return 0",
        ),
        (
            "mask-jq-time-parse-error",
            "ah_platform_source_error 'missing authenticated local platform modification time'\n    return 66",
            "ah_platform_source_error 'missing authenticated local platform modification time'\n    return 0",
        ),
        (
            "skip-nar-equality",
            '"$fetched_nar" != "$lock_nar"',
            '-z "$fetched_nar"',
        ),
        (
            "skip-mtime-equality",
            ' || "$fetched_last_modified" != "$lock_last_modified"',
            '',
        ),
        (
            "not-shallow-git-source",
            'shallow = true;',
            'shallow = false;',
        ),
        (
            "skip-preflight-before-publisher",
            'ah_platform_source_ref || return 66',
            ': # removed source authentication',
        ),
        (
            "remove-source-override",
            'command nix "$@" --override-input platform "$AH_PLATFORM_OVERRIDE_REF"',
            'command nix "$@"',
        ),
        (
            "export-only-parent-wrapper",
            'export -f ah_platform_source_error ah_platform_source_ref ah_platform_release_lock nix',
            'export -f nix',
        ),
        (
            # The BPP-M2c release branch that run 41732659870 refused: the
            # canonical lock makes Nix fetch the private GitHub input.
            "release-canonical-github-lock",
            'command nix "$@" --reference-lock-file "$release_lock" --no-update-lock-file || status=$?',
            'command nix "$@" --no-update-lock-file || status=$?',
        ),
        (
            "release-silent-relock",
            '--reference-lock-file "$release_lock" --no-update-lock-file || status=$?',
            '--reference-lock-file "$release_lock" || status=$?',
        ),
        (
            "release-lock-keeps-github-entry",
            "'.nodes.platform.locked |= {type: \"git\", url: $url, rev, narHash, lastModified, shallow: true}'",
            "'.'",
        ),
        (
            "release-lock-path-through-symlink",
            'release_lock="$(mktemp "${release_lock_dir}/ah-platform-release-lock.XXXXXX")" || {',
            'release_lock="$(mktemp "${TMPDIR:-/tmp}/ah-platform-release-lock.XXXXXX")" || {',
        ),
        (
            "release-ignores-lock-write-failure",
            'if ! ah_platform_release_lock >"$release_lock"; then',
            'if ! ah_platform_release_lock >"$release_lock" && false; then',
        ),
        (
            "comment-only-preflight-spoof",
            '  ah_platform_source_ref || return 66',
            '  : # hostile publisher bypass\n'
            '  # ah_platform_source_ref || return 66',
        ),
    )
    rejected = 0
    for label, needle, replacement in cases:
        require(original.count(needle) == 1, f"{label}: missing exact mutation fixture")
        mutant = original.replace(needle, replacement, 1)
        try:
            validate_sources({OVERRIDE_SHIM: mutant})
        except ContractError as error:
            require(
                "exact platform source-NAR shim" in str(error),
                f"{label}: rejected for the wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"exact platform shim accepted {label}")
    for label, mutant in reviewed_platform_bypass_mutants(original):
        try:
            validate_sources({OVERRIDE_SHIM: mutant})
        except ContractError as error:
            require(
                "exact platform source-NAR shim: unreviewed executable control flow"
                in str(error),
                f"{label}: reviewer bypass rejected for the wrong reason: {error}",
            )
            rejected += 1
        else:
            raise ContractError(f"exact platform shim accepted reviewer bypass {label}")
    return rejected


FAKE_NIX = r"""#!/usr/bin/env bash
set -euo pipefail
printf '%q ' "$@" >>"$NIX_CALL_LOG"
printf '\n' >>"$NIX_CALL_LOG"
[[ "${1:-}" == eval ]] || { echo "unexpected nix command: $*" >&2; exit 90; }
target="${@: -1}"
if [[ -n "${NIX_FAIL_MATCH:-}" && "$target" == *"$NIX_FAIL_MATCH"* ]]; then
  exit "${NIX_FAIL_STATUS:-42}"
fi
if [[ -n "${NIX_EMPTY_MATCH:-}" && "$target" == *"$NIX_EMPTY_MATCH"* ]]; then
  exit 0
fi
case "$target" in
  *x86_64-linux*) printf '/nix/store/test-linux-agent-harbor' ;;
  *aarch64-darwin*) printf '/nix/store/test-darwin-agent-harbor' ;;
  *) echo "unexpected eval target: $target" >&2; exit 91 ;;
esac
"""


def helper_env(
    fake_bin: Path, call_log: Path, extra: dict[str, str] | None = None
) -> dict[str, str]:
    values = {
        "PATH": f"{fake_bin}:{os.environ['PATH']}",
        "NIX_CALL_LOG": str(call_log),
    }
    if extra:
        values.update(extra)
    return clean_env(values)


def run_helper_eval(
    helper: Path,
    fake_bin: Path,
    call_log: Path,
    extra: dict[str, str] | None = None,
    output_format: str = "env",
) -> subprocess.CompletedProcess[str]:
    return run(
        [
            "bash",
            str(helper),
            "eval",
            "-o",
            output_format,
            "-p",
            "x86_64-linux,aarch64-darwin",
            LINUX_PATTERN,
        ],
        env=helper_env(fake_bin, call_log, extra),
    )


def assert_helper_behavior() -> int:
    cases = 0
    with tempfile.TemporaryDirectory(prefix="ah-nix-eval-contract-") as raw_tmp:
        tmp = Path(raw_tmp)
        fake_bin = tmp / "bin"
        write_executable(fake_bin / "nix", FAKE_NIX)

        success_log = tmp / "success.calls"
        result = run_helper_eval(HELPER, fake_bin, success_log)
        require(result.returncode == 0, f"helper success failed: {result.stderr}")
        require(
            result.stdout
            == 'STORE_PATH_x86_64_linux="/nix/store/test-linux-agent-harbor"\n'
            'STORE_PATH_aarch64_darwin="/nix/store/test-darwin-agent-harbor"\n',
            f"helper emitted unexpected success output: {result.stdout!r}",
        )
        require(
            success_log.read_text(encoding="utf-8").splitlines()
            == [
                "eval --raw .#packages.x86_64-linux.agent-harbor.outPath ",
                "eval --raw .#packages.aarch64-darwin.agent-harbor.outPath ",
            ],
            "helper did not invoke exact multi-platform nix eval argv",
        )
        cases += 1

        for match, status, expected_calls, output_format in (
            ("x86_64-linux", 42, 1, "env"),
            ("aarch64-darwin", 43, 2, "github"),
        ):
            call_log = tmp / f"fail-{status}.calls"
            github_output = tmp / f"fail-{status}.github-output"
            github_output.write_text("sentinel\n", encoding="utf-8")
            result = run_helper_eval(
                HELPER,
                fake_bin,
                call_log,
                {
                    "NIX_FAIL_MATCH": match,
                    "NIX_FAIL_STATUS": str(status),
                    "GITHUB_OUTPUT": str(github_output),
                },
                output_format,
            )
            require(result.returncode == status, f"helper masked nix exit {status}")
            require(
                result.stdout == "",
                "helper published partial output after eval failure",
            )
            require(
                github_output.read_text(encoding="utf-8") == "sentinel\n",
                "helper modified GITHUB_OUTPUT before all evaluations succeeded",
            )
            require(
                len(call_log.read_text(encoding="utf-8").splitlines())
                == expected_calls,
                "helper continued after a failed nix eval",
            )
            cases += 1

        empty_log = tmp / "empty.calls"
        result = run_helper_eval(
            HELPER,
            fake_bin,
            empty_log,
            {"NIX_EMPTY_MATCH": "aarch64-darwin"},
        )
        require(result.returncode != 0, "helper accepted an empty successful outPath")
        require(
            result.stdout == "",
            "helper published output before rejecting empty outPath",
        )
        cases += 1
    return cases


FAKE_MOCK_NIX = r"""#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$NIX_CALL_LOG"
[[ "${1:-}" == build ]] || exit 90
if [[ -n "${NIX_BUILD_EXIT:-}" ]]; then
  exit "$NIX_BUILD_EXIT"
fi
if [[ -n "${NIX_BUILD_EMPTY:-}" ]]; then
  exit 0
fi
printf '/nix/store/test-agent-harbor\n'
"""


def run_mock_source_command(
    runner: Path,
    repo: Path,
    command: str,
    extra: dict[str, str] | None = None,
) -> tuple[subprocess.CompletedProcess[str], str]:
    with tempfile.TemporaryDirectory(prefix="ah-mock-resolver-") as raw_tmp:
        tmp = Path(raw_tmp)
        fake_bin = tmp / "bin"
        call_log = tmp / "nix.calls"
        write_executable(fake_bin / "nix", FAKE_MOCK_NIX)
        write_executable(fake_bin / "jq", "#!/usr/bin/env bash\nexit 0\n")
        values = {
            "PATH": f"{fake_bin}:{os.environ['PATH']}",
            "NIX_CALL_LOG": str(call_log),
            "CARGO_TARGET_DIR": str(tmp / "empty-target"),
        }
        if extra:
            values.update(extra)
        env = clean_env(values)
        result = run(
            ["bash", "-c", f'source "$1"; {command}', "resolver", str(runner)],
            env=env,
            cwd=repo,
        )
        calls = call_log.read_text(encoding="utf-8") if call_log.exists() else ""
        return result, calls


def assert_mock_fallback() -> int:
    result, calls = run_mock_source_command(MOCK_RUNNER, ROOT, "resolve_ah_bin")
    require(result.returncode == 0, f"mock resolver failed: {result.stderr}")
    require(
        result.stdout == "/nix/store/test-agent-harbor/bin/ah\n", "wrong mock ah path"
    )
    require(
        calls == f"build {ROOT}#agent-harbor --no-link --print-out-paths\n",
        f"mock resolver used unexpected nix argv: {calls!r}",
    )
    cases = 1

    result, calls = run_mock_source_command(
        MOCK_RUNNER,
        ROOT,
        "main",
        {"NIX_BUILD_EXIT": "47"},
    )
    require(result.returncode == 47, "mock main masked Nix build exit 47")
    require(
        calls == f"build {ROOT}#agent-harbor --no-link --print-out-paths\n",
        "mock main continued after the failed fallback build",
    )
    require(
        "could not resolve ah binary (exit 47)" in result.stderr
        and "ah binary:" not in result.stderr,
        "mock main performed work after the failed fallback build",
    )
    cases += 1

    result, calls = run_mock_source_command(
        MOCK_RUNNER,
        ROOT,
        "main",
        {"NIX_BUILD_EMPTY": "1"},
    )
    require(result.returncode == 1, "mock main accepted an empty Nix output path")
    require(
        calls == f"build {ROOT}#agent-harbor --no-link --print-out-paths\n"
        and "nix returned an empty .#agent-harbor output path" in result.stderr
        and "ah binary:" not in result.stderr,
        "mock main continued after an empty fallback output",
    )
    cases += 1
    return cases


def assert_mock_tools_build() -> int:
    require(shutil.which("nix-build") is not None, "nix-build is required")
    hostile_env = clean_env({"NIX_PATH": ""})
    result = run(
        ["nix-build", "--no-out-link", str(MOCK_TOOLS)],
        env=hostile_env,
    )
    require(
        result.returncode == 0,
        f"flake-locked mock-tools build failed without NIX_PATH: {result.stderr}",
    )
    output = Path(result.stdout.strip())
    require(
        output.is_dir()
        and (output / "bin/moto-python").is_file()
        and (output / "bin/wiremock-java").is_file()
        and (output / "share/wiremock-standalone.jar").is_file(),
        f"mock-tools build produced an incomplete output: {output}",
    )

    source = read(MOCK_TOOLS)
    pinned_import = "import nixpkgsSource { inherit system; }"
    require(pinned_import in source, "mock-tools mutation fixture missing")
    mutant = source.replace(
        pinned_import,
        "import <nixpkgs> { inherit system; }",
        1,
    )
    with tempfile.TemporaryDirectory(prefix="ah-mock-tools-mutant-") as raw_tmp:
        repo = Path(raw_tmp)
        mutant_path = repo / "tests/mock-cloud/mocks.nix"
        mutant_path.parent.mkdir(parents=True)
        mutant_path.write_text(mutant, encoding="utf-8")
        shutil.copy2(ROOT / "flake.lock", repo / "flake.lock")
        result = run(
            ["nix-build", "--no-out-link", str(mutant_path)],
            env=hostile_env,
            cwd=repo,
        )
        require(
            result.returncode != 0 and "Nix search path" in result.stderr,
            "executable mock-tools oracle accepted ambient <nixpkgs> lookup",
        )
    return 2


FAKE_EVAL_HELPER = r"""#!/usr/bin/env bash
set -euo pipefail
count=0
[[ ! -f "$GENERATOR_COUNT" ]] || count=$(cat "$GENERATOR_COUNT")
count=$((count + 1))
printf '%s' "$count" >"$GENERATOR_COUNT"
printf '%s\n' "$*" >>"$GENERATOR_EVAL_LOG"
if [[ "$count" -eq "${GENERATOR_FAIL_CALL:-0}" ]]; then
  printf 'STORE_PATH_PARTIAL="/nix/store/must-not-be-used"\n'
  exit "$((40 + count))"
fi
case "$*" in
  *x86_64-linux*agent-harbor)
    printf 'STORE_PATH_x86_64_linux="/nix/store/test-linux"\n'
    printf 'STORE_PATH_aarch64_linux="/nix/store/test-linux-aarch64"\n'
    ;;
  *aarch64-darwin*ah)
    printf 'STORE_PATH_aarch64_darwin="/nix/store/test-darwin"\n'
    ;;
  *ah-agents)
    printf 'STORE_PATH_x86_64_linux="/nix/store/test-agents-linux"\n'
    printf 'STORE_PATH_aarch64_darwin="/nix/store/test-agents-darwin"\n'
    ;;
  *) echo "unexpected helper argv: $*" >&2; exit 91 ;;
esac
"""

FAKE_BUNDLER = r"""#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >>"$GENERATOR_BUNDLE_LOG"
printf '%s\n' \
  "$STORE_PATH_x86_64_linux" \
  "$STORE_PATH_aarch64_linux" \
  "$STORE_PATH_aarch64_darwin" \
  "$STORE_PATH_AGENTS_x86_64_linux" \
  "$STORE_PATH_AGENTS_aarch64_darwin" >>"$GENERATOR_BUNDLE_LOG"
mkdir -p "$1"
printf '# generated\n' >"$1/install.sh"
"""


@dataclass
class GeneratorResult:
    process: subprocess.CompletedProcess[str]
    eval_calls: list[str]
    bundle_lines: list[str]
    output_dir: str
    output_exists: bool
    artifact_exists: bool


def run_generator(source: str, fail_call: int = 0) -> GeneratorResult:
    with tempfile.TemporaryDirectory(prefix="ah-installer-generator-") as raw_tmp:
        repo = Path(raw_tmp)
        scripts = repo / "scripts"
        scripts.mkdir()
        generator = scripts / "generate-install-script.sh"
        write_executable(generator, source)
        write_executable(scripts / "nix-pkg-build.sh", FAKE_EVAL_HELPER)
        write_executable(scripts / "bundle-install-script.sh", FAKE_BUNDLER)
        count_file = repo / "count"
        eval_log = repo / "eval.calls"
        bundle_log = repo / "bundle.calls"
        output_dir = repo / "output"
        env = clean_env(
            {
                "GENERATOR_COUNT": str(count_file),
                "GENERATOR_EVAL_LOG": str(eval_log),
                "GENERATOR_BUNDLE_LOG": str(bundle_log),
                "GENERATOR_FAIL_CALL": str(fail_call),
            }
        )
        process = run(["bash", str(generator), str(output_dir)], env=env, cwd=repo)
        return GeneratorResult(
            process=process,
            eval_calls=(
                eval_log.read_text(encoding="utf-8").splitlines()
                if eval_log.exists()
                else []
            ),
            bundle_lines=(
                bundle_log.read_text(encoding="utf-8").splitlines()
                if bundle_log.exists()
                else []
            ),
            output_dir=str(output_dir),
            output_exists=output_dir.exists(),
            artifact_exists=(output_dir / "install.sh").exists(),
        )


EXPECTED_GENERATOR_CALLS = [
    f"eval -o env -p x86_64-linux,aarch64-linux {LINUX_PATTERN}",
    f"eval -o env -p aarch64-darwin {DARWIN_PATTERN}",
    f"eval -o env {AGENTS_PATTERN}",
]


def assert_generator_behavior() -> int:
    source = read(GENERATOR)
    result = run_generator(source)
    require(
        result.process.returncode == 0,
        f"generator success failed: {result.process.stderr}",
    )
    require(
        result.eval_calls == EXPECTED_GENERATOR_CALLS,
        "generator eval argv/order changed",
    )
    require(
        result.bundle_lines
        == [
            result.output_dir,
            "/nix/store/test-linux",
            "/nix/store/test-linux-aarch64",
            "/nix/store/test-darwin",
            "/nix/store/test-agents-linux",
            "/nix/store/test-agents-darwin",
        ],
        f"bundler received incomplete paths: {result.bundle_lines!r}",
    )
    require(result.artifact_exists, "successful generator did not create installer")
    cases = 1

    for failed_call in (1, 2, 3):
        result = run_generator(source, failed_call)
        expected_status = 40 + failed_call
        require(
            result.process.returncode == expected_status,
            f"generator masked evaluation exit {expected_status}",
        )
        require(
            result.eval_calls == EXPECTED_GENERATOR_CALLS[:failed_call],
            f"generator continued after evaluation {failed_call} failed",
        )
        require(
            result.bundle_lines == [], "generator bundled partial evaluation results"
        )
        require(
            not result.output_exists,
            "generator created output after evaluation failure",
        )
        require(
            not result.artifact_exists, "generator left a partial installer artifact"
        )
        cases += 1
    return cases


def assert_executable_mutations_rejected() -> int:
    generator = read(GENERATOR)
    mutations: list[tuple[str, str]] = [
        (LINUX_PATTERN, ".#packages.{system}.agent-harbor-cli"),
        (
            """if linux_env=$("$eval_helper" eval -o env -p x86_64-linux,aarch64-linux '.#packages.{system}.agent-harbor'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the Linux install payload (exit $eval_status)" >&2
  exit "$eval_status"
fi""",
            """linux_env=$("$eval_helper" eval -o env -p x86_64-linux,aarch64-linux '.#packages.{system}.agent-harbor' || true)""",
        ),
        (
            """if darwin_env=$("$eval_helper" eval -o env -p aarch64-darwin '.#packages.{system}.ah'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the macOS install payload (exit $eval_status)" >&2
  exit "$eval_status"
fi""",
            """darwin_env=$("$eval_helper" eval -o env -p aarch64-darwin '.#packages.{system}.ah' || true)""",
        ),
        (
            """if agents_env=$("$eval_helper" eval -o env '.#packages.{system}.ah-agents'); then
  :
else
  eval_status=$?
  echo "Failed to evaluate the agent bundle payloads (exit $eval_status)" >&2
  exit "$eval_status"
fi""",
            """agents_env=$("$eval_helper" eval -o env '.#packages.{system}.ah-agents' || true)""",
        ),
    ]
    rejected = 0
    for index, (needle, replacement) in enumerate(mutations):
        require(needle in generator, f"generator mutation fixture missing: {needle}")
        mutant = generator.replace(needle, replacement, 1)
        if index == 0:
            observed = run_generator(mutant)
            if observed.eval_calls != EXPECTED_GENERATOR_CALLS:
                rejected += 1
                continue
        else:
            observed = run_generator(mutant, index)
            if (
                observed.process.returncode != 40 + index
                or observed.bundle_lines
                or observed.output_exists
            ):
                rejected += 1
                continue
        raise ContractError(
            f"executable generator oracle accepted hostile mutation {index}"
        )

    eval_guard = """    local store_path eval_status
    if store_path=$(nix eval --raw "${flake_output}.outPath"); then
      :
    else
      eval_status=$?
      error "Failed to evaluate $flake_output (nix exit $eval_status)"
      return "$eval_status"
    fi
    if [[ -z "$store_path" ]]; then
      error "Failed to evaluate $flake_output: nix returned an empty outPath"
      return 1
    fi"""
    masked_eval = """    local store_path
    store_path=$(nix eval --raw "${flake_output}.outPath" 2>/dev/null || echo "")"""
    helper = read(HELPER)
    require(eval_guard in helper, "helper failure-mask mutation fixture missing")
    with tempfile.TemporaryDirectory(prefix="ah-helper-mutant-") as raw_tmp:
        tmp = Path(raw_tmp)
        fake_bin = tmp / "bin"
        fake_bin.mkdir()
        write_executable(fake_bin / "nix", FAKE_NIX)
        mutant_helper = tmp / "nix-pkg-build.sh"
        write_executable(mutant_helper, helper.replace(eval_guard, masked_eval, 1))
        result = run_helper_eval(
            mutant_helper,
            fake_bin,
            tmp / "nix.calls",
            {"NIX_FAIL_MATCH": "x86_64-linux", "NIX_FAIL_STATUS": "42"},
        )
        if result.returncode != 42 or result.stdout:
            rejected += 1
        else:
            raise ContractError(
                "executable helper oracle accepted masked nix eval failure"
            )

    mock_runner = read(MOCK_RUNNER)
    masked_outer_status = mock_runner.replace(
        '    return "$resolve_status"',
        '    fail "could not resolve ah binary (exit $resolve_status)"',
        1,
    )
    require(masked_outer_status != mock_runner, "mock status mutation fixture missing")
    with tempfile.TemporaryDirectory(prefix="ah-mock-mutant-") as raw_tmp:
        tmp = Path(raw_tmp)
        runner = tmp / "tests/mock-cloud/run.sh"
        write_executable(runner, masked_outer_status)
        result, _ = run_mock_source_command(
            runner,
            tmp,
            "main",
            {"NIX_BUILD_EXIT": "47"},
        )
        require(
            result.returncode != 47,
            "executable mock oracle accepted masked outer build status",
        )
        rejected += 1
    return rejected


FAKE_OVERRIDE_NIX = r"""#!/usr/bin/env bash
set -euo pipefail
kind="${1:-}"
if [[ "$kind" == eval && "$*" == *builtins.fetchTree* ]]; then kind=metadata; fi
record="$*"
if [[ "${NIX_FAKE_LEAK_ON:-}" == "$kind" ]]; then
  record+=" ${NIX_FAKE_LEAK_URL:-}"
fi
printf '%s\n' "$record" >>"$NIX_CALL_LOG"
if [[ "${1:-}" == eval && "$*" == *builtins.fetchTree* ]]; then
  [[ "${AH_PLATFORM_REV:-}" == "$EXPECTED_PLATFORM_REV" ]] || exit 92
  [[ -z "${NIX_FAKE_METADATA_STATUS:-}" ]] || exit "$NIX_FAKE_METADATA_STATUS"
  [[ -z "${NIX_FAKE_INVALID_METADATA:-}" ]] || { printf 'not-json\n'; exit 0; }
  printf '{"narHash":"%s","lastModified":%s}\n' \
    "${NIX_FAKE_NAR:-$EXPECTED_PLATFORM_NAR}" "$EXPECTED_PLATFORM_LAST_MODIFIED"
  exit 0
fi
case " $* " in
  *" github:agent-harbor/platform "*|*" github.com/agent-harbor/platform "*)
    echo "private platform URL reached fake nix" >&2
    exit 93
    ;;
esac
expected="git+file:${EXPECTED_PLATFORM_DIR}?rev=${EXPECTED_PLATFORM_REV}&shallow=1"
case " $* " in
  *" --override-input platform $expected "*) ;;
  *) echo "missing exact local platform override: $*" >&2; exit 94 ;;
esac
case "${1:-}" in
  build) printf '/nix/store/test-overridden-build\n' ;;
  eval) printf '/nix/store/test-overridden-eval' ;;
  derivation) [[ "${2:-}" == show ]] && printf '{}\n' ;;
  *) echo "unexpected command: $*" >&2; exit 95 ;;
esac
"""

FAKE_OVERRIDE_GIT = r'''#!/usr/bin/env bash
set -euo pipefail
if [[ "${AH_TEST_GIT_FAIL:-}" == 1 && "$*" == *HEAD:platform* ]]; then exit 47; fi
if [[ "${AH_TEST_GIT_LINK_STALE:-}" == 1 && "$*" == *HEAD:platform* ]]; then
  printf '%s\n' "a3d408e487fafab6c25f17fa5dd0fe309d277408"; exit 0
fi
if [[ "${AH_TEST_GIT_STATUS_DIRTY:-}" == 1 && "$*" == *"status --porcelain --untracked-files=normal"* ]]; then
  printf '?? untracked-foreign-file\n'; exit 0
fi
if [[ "${AH_TEST_GIT_HEAD_FLIP:-}" == 1 && "$*" == *"rev-parse HEAD" ]]; then
  count=0
  if [[ -f "$AH_TEST_GIT_HEAD_CALLS" ]]; then
    read -r count <"$AH_TEST_GIT_HEAD_CALLS"
  fi
  count=$((count + 1))
  printf '%s\n' "$count" >"$AH_TEST_GIT_HEAD_CALLS"
  if (( count > 1 )); then
    printf '%s\n' "78b084a7a85c651dc0c85d5496bab895e844c7c1"; exit 0
  fi
fi
exec "$AH_TEST_REAL_GIT" "$@"
'''


# The first fake-Nix call must be this local, immutable Git-NAR attestation;
# the second must be the exact command-specific local override below. Matching
# the whole calls also rejects injected remote refs in metadata, not just in
# the subsequent publisher/evaluator call. A runner path is data, not a URL.
EXPECTED_LOCAL_PLATFORM_METADATA_CALL = (
    'eval --json --impure --expr let tree = builtins.fetchTree { type = "git"; '
    'url = "file://" + builtins.getEnv "AH_PLATFORM_DIR"; '
    'rev = builtins.getEnv "AH_PLATFORM_REV"; shallow = true; }; '
    'in { narHash = tree.narHash; lastModified = tree.lastModified; }'
)
PRIVATE_PLATFORM_REMOTE_URL = re.compile(
    r'(?<![A-Za-z0-9/._-])(?:github:agent-harbor/platform|'
    r'(?:(?:git\+)?(?:https?|ssh|git)://(?:[^/\s@]+@)?|git@)?'
    r"github\.com[:/]agent-harbor/platform)(?:\.git)?/?(?=$|[?\s&#\"'])",
    re.IGNORECASE,
)


def require_exact_local_platform_calls(call_log: str, expected_command: str, label: str) -> None:
    """Authenticate both Nix calls without treating local runner path names as URLs."""

    calls = call_log.splitlines()
    require(
        PRIVATE_PLATFORM_REMOTE_URL.search(call_log) is None,
        f"{label}: private platform remote URL leaked",
    )
    require(
        calls == [EXPECTED_LOCAL_PLATFORM_METADATA_CALL, expected_command],
        f"{label}: exact local Git-NAR attestation and override required",
    )


def assert_private_platform_url_oracle() -> int:
    """Exercise legitimate runner paths and hostile remote refs in both calls."""

    revision = PLATFORM_REV
    runner_path = "/var/lib/github-runner-work/agent-harbor/_work/agent-harbor/platform"
    command = (
        "build -L .#agent-harbor --no-link --print-out-paths "
        f"--override-input platform git+file:{runner_path}?rev={revision}&shallow=1"
    )
    valid_calls = f"{EXPECTED_LOCAL_PLATFORM_METADATA_CALL}\n{command}\n"
    require_exact_local_platform_calls(valid_calls, command, "runner-style local path")
    cases = 1
    for remote in (
        "github:agent-harbor/platform",
        "github.com/agent-harbor/platform",
        "https://github.com/agent-harbor/platform",
        "git+https://x-access-token:sentinel@github.com/agent-harbor/platform",
        "ssh://git@github.com/agent-harbor/platform",
        "git@github.com:agent-harbor/platform",
        "https://github.com/agent-harbor/platform.git?rev=sentinel",
        "git+ssh://git@github.com/agent-harbor/platform.git#HEAD",
        "git://github.com/agent-harbor/platform.git",
        "git+git://github.com/agent-harbor/platform?rev=sentinel",
        "http://github.com/agent-harbor/platform#HEAD",
        "HTTPS://GITHUB.COM/AGENT-HARBOR/PLATFORM",
    ):
        require(
            PRIVATE_PLATFORM_REMOTE_URL.search(remote) is not None,
            f"private platform remote URL oracle missed {remote!r}",
        )
        # Even if a future caller accidentally supplies the leaked command as
        # its expected value, exact-call identity cannot excuse the remote
        # URL. This mutation fails if the separate URL guard is removed.
        hostile_expected_command = f"{command} {remote}"
        try:
            require_exact_local_platform_calls(
                f"{EXPECTED_LOCAL_PLATFORM_METADATA_CALL}\n{hostile_expected_command}\n",
                hostile_expected_command,
                "remote URL despite matching command identity",
            )
        except ContractError:
            cases += 1
        else:
            raise ContractError(f"private platform remote URL guard accepted {remote!r}")
        for call_index in (0, 1):
            mutant = valid_calls.splitlines()
            mutant[call_index] += f" {remote}"
            try:
                require_exact_local_platform_calls("\n".join(mutant), command, "remote mutant")
            except ContractError:
                cases += 1
            else:
                raise ContractError(f"private platform remote URL survived call {call_index}")
    for label, mutant in (
        ("missing metadata", command),
        ("missing override", EXPECTED_LOCAL_PLATFORM_METADATA_CALL),
        ("reordered calls", f"{command}\n{EXPECTED_LOCAL_PLATFORM_METADATA_CALL}"),
        ("extra local call", f"{valid_calls}{command}"),
        ("path override", valid_calls.replace("git+file:", "path:", 1)),
    ):
        try:
            require_exact_local_platform_calls(mutant, command, label)
        except ContractError:
            cases += 1
        else:
            raise ContractError(f"local platform call oracle accepted {label}")
    return cases


def assert_local_platform_override() -> int:
    cases = 0
    with tempfile.TemporaryDirectory(prefix="ah-local-platform-") as raw_tmp:
        tmp = Path(raw_tmp)
        platform = ROOT / "platform"
        fake_bin = tmp / "bin"
        fake_bin.mkdir()
        write_executable(fake_bin / "nix", FAKE_OVERRIDE_NIX)
        call_log = tmp / "nix.calls"
        env = clean_env(
            {
                "PATH": f"{fake_bin}:{os.environ['PATH']}",
                "NIX_CALL_LOG": str(call_log),
                "EXPECTED_PLATFORM_DIR": str(platform),
                "EXPECTED_PLATFORM_REV": PLATFORM_REV,
                "EXPECTED_PLATFORM_NAR": PLATFORM_NAR,
                "EXPECTED_PLATFORM_LAST_MODIFIED": str(PLATFORM_LAST_MODIFIED),
                "AH_PLATFORM_DIR": str(platform),
            }
        )

        result = run(
            ["bash", str(HELPER), "build", "--no-push", ".#agent-harbor"],
            env=env,
        )
        require(result.returncode == 0, f"local-platform build failed: {result.stderr}")
        expected_build = (
            "build -L .#agent-harbor --no-link --print-out-paths "
            f"--override-input platform git+file:{platform}?rev={PLATFORM_REV}&shallow=1"
        )
        require_exact_local_platform_calls(
            call_log.read_text(encoding="utf-8"), expected_build, "publisher build"
        )
        cases += 1

        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash",
                str(HELPER),
                "eval",
                "-o",
                "env",
                "-p",
                "x86_64-linux",
                LINUX_PATTERN,
            ],
            env=env,
        )
        require(result.returncode == 0, f"local-platform eval failed: {result.stderr}")
        expected_eval = (
            "eval --raw .#packages.x86_64-linux.agent-harbor.outPath "
            f"--override-input platform git+file:{platform}?rev={PLATFORM_REV}&shallow=1"
        )
        require_exact_local_platform_calls(
            call_log.read_text(encoding="utf-8"), expected_eval, "installer eval"
        )
        cases += 1

        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash", "-c",
                'source "$1"; nix derivation show .#webui-csr-deps',
                "derivation", str(OVERRIDE_SHIM),
            ],
            env=env,
        )
        require(result.returncode == 0, f"local-platform derivation failed: {result.stderr}")
        expected_derivation = (
            "derivation show .#webui-csr-deps "
            f"--override-input platform git+file:{platform}?rev={PLATFORM_REV}&shallow=1"
        )
        require_exact_local_platform_calls(
            call_log.read_text(encoding="utf-8"), expected_derivation, "lint derivation"
        )
        cases += 1

        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash", "-c",
                'source "$1"; bash -c "nix derivation show .#webui-csr-deps"',
                "nested", str(OVERRIDE_SHIM),
            ],
            env=env,
        )
        require(
            result.returncode == 0,
            "exported Nix shim lost its source helper functions in a child Bash",
        )
        require_exact_local_platform_calls(
            call_log.read_text(encoding="utf-8"), expected_derivation, "nested lint derivation"
        )
        cases += 1

        # A hostile fake Nix can return success while logging a remote ref in
        # either the attestation or a publisher/evaluator command. The oracle
        # must reject all four command shapes even though Nix's status is zero.
        for label, command, invocation in (
            ("build", expected_build, ["bash", str(HELPER), "build", "--no-push", ".#agent-harbor"]),
            (
                "eval", expected_eval,
                ["bash", str(HELPER), "eval", "-o", "env", "-p", "x86_64-linux", LINUX_PATTERN],
            ),
            (
                "derivation", expected_derivation,
                ["bash", "-c", 'source "$1"; nix derivation show .#webui-csr-deps', "derivation", str(OVERRIDE_SHIM)],
            ),
            (
                "metadata", expected_derivation,
                ["bash", "-c", 'source "$1"; nix derivation show .#webui-csr-deps', "metadata", str(OVERRIDE_SHIM)],
            ),
        ):
            call_log.write_text("", encoding="utf-8")
            result = run(
                invocation,
                env={
                    **env,
                    "NIX_FAKE_LEAK_ON": label,
                    "NIX_FAKE_LEAK_URL": "git+https://x-access-token:sentinel@github.com/agent-harbor/platform",
                },
            )
            require(result.returncode == 0, f"{label} leak fixture failed before oracle: {result.stderr}")
            try:
                require_exact_local_platform_calls(
                    call_log.read_text(encoding="utf-8"), command, f"{label} runtime leak"
                )
            except ContractError:
                cases += 1
            else:
                raise ContractError(f"{label} remote ref leak was accepted")

        for label, override in (
            ("wrong-platform-NAR", {"NIX_FAKE_NAR": "sha256-INCOMPATIBLE"}),
            ("failed-Nix-metadata", {"NIX_FAKE_METADATA_STATUS": "47"}),
            ("invalid-Nix-metadata", {"NIX_FAKE_INVALID_METADATA": "1"}),
        ):
            call_log.write_text("", encoding="utf-8")
            result = run(
                [
                    "bash", "-c",
                    'source "$1"; nix derivation show .#webui-csr-deps',
                    label, str(OVERRIDE_SHIM),
                ],
                env={**env, **override},
            )
            require(
                result.returncode == 66
                and len(call_log.read_text(encoding="utf-8").splitlines()) == 1
                and "builtins.fetchTree" in call_log.read_text(encoding="utf-8"),
                f"{label} reached the publisher or did not fail closed",
            )
            cases += 1

        real_git = shutil.which("git")
        require(real_git is not None, "Git is required for the exact source runtime")
        write_executable(fake_bin / "git", FAKE_OVERRIDE_GIT)
        env["AH_TEST_REAL_GIT"] = real_git
        for label, override in (
            ("dirty-platform-checkout", {"AH_TEST_GIT_STATUS_DIRTY": "1"}),
            ("stale-superproject-gitlink", {"AH_TEST_GIT_LINK_STALE": "1"}),
            ("failed-superproject-git", {"AH_TEST_GIT_FAIL": "1"}),
        ):
            call_log.write_text("", encoding="utf-8")
            result = run(
                [
                    "bash", "-c",
                    'source "$1"; nix derivation show .#webui-csr-deps',
                    label, str(OVERRIDE_SHIM),
                ],
                env={**env, "AH_TEST_REAL_GIT": real_git, **override},
            )
            require(
                result.returncode == 66
                and call_log.read_text(encoding="utf-8") == "",
                f"{label} reached Nix or did not fail closed",
            )
            cases += 1

        standalone = tmp / "standalone" / "platform"
        (standalone / "crates").mkdir(parents=True)
        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash", "-c",
                'source "$1"; nix derivation show .#webui-csr-deps',
                "standalone", str(OVERRIDE_SHIM),
            ],
            env={**env, "AH_PLATFORM_DIR": str(standalone), "AH_TEST_REAL_GIT": real_git},
        )
        require(
            result.returncode == 66 and call_log.read_text(encoding="utf-8") == "",
            "standalone platform path without a superproject Git source was accepted",
        )
        cases += 1

        missing_log = tmp / "missing.calls"
        missing_env = clean_env(
            {
                "PATH": f"{fake_bin}:{os.environ['PATH']}",
                "NIX_CALL_LOG": str(missing_log),
                "EXPECTED_PLATFORM_DIR": str(tmp / "missing"),
                "AH_PLATFORM_DIR": str(tmp / "missing"),
            }
        )
        result = run(
            ["bash", str(HELPER), "build", "--no-push", ".#agent-harbor"],
            env=missing_env,
        )
        require(
            result.returncode == 66, "missing platform checkout did not fail closed"
        )
        require(
            not missing_log.exists(),
            "helper invoked Nix after platform checkout failure",
        )
        cases += 1

        mutant_scripts = tmp / "mutant" / "scripts"
        mutant_scripts.mkdir(parents=True)
        helper_source = read(HELPER)
        shim_source = read(OVERRIDE_SHIM)
        mutant_helper = mutant_scripts / "nix-pkg-build.sh"

        write_executable(
            mutant_helper,
            helper_source.replace(
                'source "${script_dir}/nix-override-shim.sh"',
                ": # hostile removal of local override",
                1,
            ),
        )
        (mutant_scripts / "nix-override-shim.sh").write_text(
            shim_source, encoding="utf-8"
        )
        call_log.write_text("", encoding="utf-8")
        result = run(
            ["bash", str(mutant_helper), "build", "--no-push", ".#agent-harbor"],
            env=env,
        )
        require(
            result.returncode == 94, "oracle accepted helper without local override"
        )
        cases += 1

        write_executable(mutant_helper, helper_source)
        (mutant_scripts / "nix-override-shim.sh").write_text(
            shim_source.replace('*" eval "*', '*" flake "*', 1),
            encoding="utf-8",
        )
        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash",
                str(mutant_helper),
                "eval",
                "-o",
                "env",
                "-p",
                "x86_64-linux",
                LINUX_PATTERN,
            ],
            env=env,
        )
        require(result.returncode == 94, "oracle accepted shim without eval override")
        cases += 1

        (mutant_scripts / "nix-override-shim.sh").write_text(
            shim_source.replace(' | *" derivation show "*', "", 1),
            encoding="utf-8",
        )
        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash", "-c",
                'source "$1"; nix derivation show .#webui-csr-deps',
                "derivation", str(mutant_scripts / "nix-override-shim.sh"),
            ],
            env=env,
        )
        require(result.returncode == 94, "oracle accepted shim without derivation override")
        cases += 1

        exported_helpers = "export -f ah_platform_source_error ah_platform_source_ref ah_platform_release_lock nix"
        require(shim_source.count(exported_helpers) == 1, "nested-mutant: missing exact export fixture")
        (mutant_scripts / "nix-override-shim.sh").write_text(
            shim_source.replace(
                exported_helpers,
                "export -f nix",
                1,
            ),
            encoding="utf-8",
        )
        call_log.write_text("", encoding="utf-8")
        result = run(
            [
                "bash", "-c",
                'source "$1"; bash -c "nix derivation show .#webui-csr-deps"',
                "nested-mutant", str(mutant_scripts / "nix-override-shim.sh"),
            ],
            env=env,
        )
        require(
            result.returncode != 0 and call_log.read_text(encoding="utf-8") == "",
            "child Bash accepted an exported wrapper without its required helper functions",
        )
        cases += 1
    return cases


def assert_reviewer_platform_bypass_runtime() -> int:
    """Prove the reviewed guards stop inputs that the bypass mutants publish."""

    with tempfile.TemporaryDirectory(prefix="ah-platform-review-bypass-") as raw_tmp:
        tmp = Path(raw_tmp)
        platform = ROOT / "platform"
        fake_bin = tmp / "bin"
        fake_bin.mkdir()
        write_executable(fake_bin / "nix", FAKE_OVERRIDE_NIX)
        write_executable(fake_bin / "git", FAKE_OVERRIDE_GIT)
        real_git = shutil.which("git")
        require(real_git is not None, "Git is required for reviewer bypass runtime")
        call_log = tmp / "nix.calls"
        env = clean_env(
            {
                "PATH": f"{fake_bin}:{os.environ['PATH']}",
                "NIX_CALL_LOG": str(call_log),
                "AH_TEST_REAL_GIT": real_git,
                "AH_PLATFORM_DIR": str(platform),
                "EXPECTED_PLATFORM_DIR": str(platform),
                "EXPECTED_PLATFORM_REV": PLATFORM_REV,
                "EXPECTED_PLATFORM_NAR": PLATFORM_NAR,
                "EXPECTED_PLATFORM_LAST_MODIFIED": str(PLATFORM_LAST_MODIFIED),
            }
        )
        mutants = dict(reviewed_platform_bypass_mutants(read(OVERRIDE_SHIM)))
        mutant_paths = {}
        for label, source in mutants.items():
            path = tmp / f"{label}.sh"
            write_executable(path, source)
            mutant_paths[label] = path

        def invoke(path: Path, extra: dict[str, str]) -> tuple[subprocess.CompletedProcess[str], list[str]]:
            call_log.write_text("", encoding="utf-8")
            result = run(
                ["bash", "-c", 'source "$1"; nix derivation show .#webui-csr-deps',
                 "source", str(path)],
                env={**env, **extra},
            )
            return result, call_log.read_text(encoding="utf-8").splitlines()

        publisher = (
            "derivation show .#webui-csr-deps --override-input platform "
            f"git+file:{platform}?rev={PLATFORM_REV}&shallow=1"
        )
        scenarios = (
            ("early-checkout-return", {"AH_TEST_GIT_STATUS_DIRTY": "1"}, 0),
            ("early-checkout-return", {"AH_TEST_GIT_LINK_STALE": "1"}, 0),
            ("conditional-source-skip", {
                "AH_TEST_GIT_LINK_STALE": "1", "AH_TEST_SKIP_PLATFORM_SOURCE": "1"}, 0),
            ("masked-unreachable-source-check", {
                "NIX_FAKE_NAR": "sha256-INCOMPATIBLE"}, 1),
            ("early-unreviewed-publisher", {
                "AH_TEST_GIT_STATUS_DIRTY": "1", "AH_TEST_SKIP_PLATFORM_SOURCE": "1"}, 0),
            ("early-unreviewed-publisher", {
                "NIX_FAKE_NAR": "sha256-INCOMPATIBLE", "AH_TEST_SKIP_PLATFORM_SOURCE": "1"}, 1),
        )
        cases = 0
        for label, extra, baseline_metadata_calls in scenarios:
            guarded, guarded_calls = invoke(OVERRIDE_SHIM, extra)
            require(
                guarded.returncode == 66
                and len(guarded_calls) == baseline_metadata_calls
                and all("derivation show" not in call for call in guarded_calls),
                f"current shim did not refuse {label} hostile source before publisher "
                f"(status={guarded.returncode}, Nix calls={len(guarded_calls)}, "
                f"publisher reached={any('derivation show' in call for call in guarded_calls)})",
            )
            bypassed, bypass_calls = invoke(mutant_paths[label], extra)
            require(
                bypassed.returncode == 0
                and bypass_calls[-1:] == [publisher],
                f"{label} runtime fixture did not demonstrate a reached publisher",
            )
            cases += 1

        # A second moving HEAD read after the authenticated NAR can replace the
        # sealed gitlink revision. The reviewed code uses its stored gitlink.
        for label, source_path, expected_status, expected_rev in (
            ("reviewed-head-stable", OVERRIDE_SHIM, 0,
             PLATFORM_REV),
            ("second-moving-head", mutant_paths["second-moving-override-after-NAR"],
              94, "78b084a7a85c651dc0c85d5496bab895e844c7c1"),
        ):
            result, calls = invoke(
                source_path,
                {"AH_TEST_GIT_HEAD_FLIP": "1",
                 "AH_TEST_GIT_HEAD_CALLS": str(tmp / f"{label}.head.calls")},
            )
            require(
                result.returncode == expected_status
                and len(calls) == 2
                and "builtins.fetchTree" in calls[0]
                and "derivation show .#webui-csr-deps" in calls[1]
                and f"rev={expected_rev}&shallow=1" in calls[1],
                f"{label} did not preserve the reviewed revision under a moving HEAD",
            )
            cases += 1
    return cases


def assert_real_platform_nar_parity() -> int:
    """Prove Nix itself resolves the Git override to the exact locked NAR."""

    revision = PLATFORM_REV
    reference = f"git+file:{ROOT / 'platform'}?rev={revision}&shallow=1"
    result = run(
        ["nix", "flake", "metadata", "--json", ".", "--override-input", "platform", reference],
        env=clean_env(),
    )
    require(result.returncode == 0, f"local platform flake metadata failed: {result.stderr}")
    locked = json.loads(read(ROOT / "flake.lock"))["nodes"]["platform"]["locked"]
    override = json.loads(result.stdout)["locks"]["nodes"]["platform"]["locked"]
    require(
        override.get("rev") == locked["rev"] == revision
        and override.get("narHash") == locked["narHash"]
        and override.get("lastModified") == locked["lastModified"]
        and override.get("shallow") is True,
        "actual Nix flake metadata did not preserve the pinned Git revision/NAR/time",
    )
    env = clean_env({"AH_PLATFORM_DIR": str(ROOT / "platform")})
    derivation = run(
        [
            "bash", "-c",
            'source "$1"; nix derivation show .#webui-csr-deps >/dev/null',
            "real-derivation", str(OVERRIDE_SHIM),
        ],
        env=env,
    )
    require(
        derivation.returncode == 0,
        f"real local Git-sourced WebUI derivation failed: {derivation.stderr}",
    )
    return 2


def assert_real_nix_exports() -> int:
    if shutil.which("nix") is None:
        raise ContractError("nix is required for the flake-output contract")
    result = run(
        [
            "nix",
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--json",
            ".#packages.x86_64-linux",
            "--apply",
            "builtins.attrNames",
        ],
        env=clean_env(),
    )
    require(
        result.returncode == 0, f"real Nix export evaluation failed: {result.stderr}"
    )
    exports = json.loads(result.stdout)
    require(
        {"agent-harbor", "ah", "ah-agents"}.issubset(exports),
        f"real Nix eval omitted a supported executable output: {exports}",
    )
    require(
        STALE_OUTPUT not in exports,
        "real Nix eval still exports the removed agent-harbor-cli output",
    )
    return 1


def main() -> None:
    validate_sources()
    source_mutants = assert_source_mutations_rejected()
    lint_source_mutants = assert_lint_private_source_mutations_rejected()
    lint_artifact_mutants = assert_lint_failure_artifact_mutations_rejected()
    lint_artifact_runtime = assert_lint_failure_log_runtime()
    lint_guard_cases = assert_lint_token_confinement_runtime()
    nix_setup_mutants = assert_nix_setup_token_confinement_mutants()
    nix_setup_guard_cases = assert_nix_setup_token_confinement_runtime()
    platform_source_mutants = assert_exact_platform_shim_mutations_rejected()
    helper_cases = assert_helper_behavior()
    mock_cases = assert_mock_fallback()
    mock_tools_cases = assert_mock_tools_build()
    generator_cases = assert_generator_behavior()
    executable_mutants = assert_executable_mutations_rejected()
    url_oracle_cases = assert_private_platform_url_oracle()
    override_cases = assert_local_platform_override()
    reviewer_bypass_cases = assert_reviewer_platform_bypass_runtime()
    real_platform_parity = assert_real_platform_nar_parity()
    real_nix_cases = assert_real_nix_exports()
    print(
        "validated current flake outputs: "
        f"{source_mutants} source mutants, {lint_source_mutants} lint source mutants, "
        f"{lint_artifact_mutants} lint artifact mutants, {lint_artifact_runtime} unique failure-log runtime case, "
        f"{lint_guard_cases} lint token guards, {nix_setup_mutants} Nix setup mutants, "
        f"{nix_setup_guard_cases} Nix publisher token guards, "
        f"{platform_source_mutants} platform source mutants, "
        f"{helper_cases} helper cases, "
        f"{mock_cases} mock fallback, {mock_tools_cases} mock-tools builds, "
        f"{generator_cases} generator cases, "
        f"{executable_mutants} executable mutants, {url_oracle_cases} URL oracle cases, {override_cases} local overrides, "
        f"{reviewer_bypass_cases} reviewer bypass runtime cases, "
        f"{real_platform_parity} real platform NAR/derivation checks, "
        f"{real_nix_cases} real Nix export eval"
    )


def main_lint_artifact() -> None:
    """Fast, independent source/runtime oracle for a pre-merge CI correction."""

    workflow = read(CI_WORKFLOW)
    validate_required_wrapper(read(NIX_FLAKE_WRAPPER))
    validate_lint_private_source(workflow)
    validate_lint_failure_artifact(workflow)
    mutants = assert_lint_failure_artifact_mutations_rejected()
    runtime = assert_lint_failure_log_runtime()
    print(f"validated failure-only lint artifact: {mutants} hostile effective workflows, {runtime} unique failure-log runtime case")


def main_private_url_oracle() -> None:
    """Fast fake-Nix runtime coverage for local checkout versus remote URLs."""

    validate_sources()
    url_cases = assert_private_platform_url_oracle()
    runtime_cases = assert_local_platform_override()
    print(
        f"validated local platform URL oracle: {url_cases} synthetic path/remote mutants, "
        f"{runtime_cases} authenticated fake-Nix runtime cases"
    )


if __name__ == "__main__":
    try:
        if sys.argv[1:] == ["--lint-artifact-only"]:
            main_lint_artifact()
        elif sys.argv[1:] == ["--private-url-only"]:
            main_private_url_oracle()
        elif not sys.argv[1:]:
            main()
        else:
            raise ContractError("usage: nix_flake_output_contract.py [--lint-artifact-only|--private-url-only]")
    except ContractError as error:
        raise SystemExit(f"contract failure: {error}") from error
