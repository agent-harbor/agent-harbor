#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Contract and executable regression tests for product Attic CI usage."""

from __future__ import annotations

import copy
import json
import os
from pathlib import Path
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = ROOT / ".github" / "workflows"
HELPER_PATH = ROOT / "scripts" / "nix-pkg-build.sh"
SETUP_ACTION = "uses: metacraft-labs/nixos-modules/.github/setup-nix@main"

EXPECTED_CALLERS = {
    "agent-version-matrix.yml": 2,
    "ci.yml": 14,
    "cloud-adapter-mocks.yml": 1,
    "durable-ha-ci.yml": 2,
    "electron-tests.yml": 2,
    "fs-tests.yml": 2,
    "gui-tests.yml": 3,
    "nix-ci.yml": 4,
    "packer-images.yml": 2,
    "release.yml": 9,
    "reusable-deploy-site.yml": 1,
    "sync-openapi.yml": 1,
    "webui-tests.yml": 6,
}

READ_INPUTS = {
    "trusted-public-keys": "${{ vars.ATTIC_TRUSTED_PUBLIC_KEY }}",
    "substituters": "${{ vars.ATTIC_SUBSTITUTER }}",
}

PUBLISH_ENV = {
    "ATTIC_TOKEN": "${{ secrets.ATTIC_TOKEN }}",
    "ATTIC_CACHE": "${{ vars.ATTIC_CACHE }}",
    "ATTIC_ENDPOINT": "${{ vars.ATTIC_ENDPOINT }}",
    "ATTIC_SUBSTITUTER": "${{ vars.ATTIC_SUBSTITUTER }}",
}

NIX_CI_PUBLISH_ENV = {
    "AH_PLATFORM_DIR": "${{ github.workspace }}/platform",
    **PUBLISH_ENV,
}

MASK_BLOCK = """  # Emit the documented workflow command before dispatch. Keeping it outside
  # cmd_build is important because cmd_metadata captures cmd_build's stdout as
  # the built store path.
  if [[ "$command" == "build" || "$command" == "metadata" ]]; then
    if [[ -n "${GITHUB_ACTIONS:-}" && -n "${ATTIC_TOKEN:-}" ]]; then
      printf '::add-mask::%s\\n' "$ATTIC_TOKEN"
    fi
  fi

"""

NIX_BUILD_BLOCK = """  local out_paths
  local build_status
  if out_paths=$(nix build -L "$flake_output" --no-link --print-out-paths); then
    :
  else
    build_status=$?
    error "Nix build failed for $flake_output"
    return "$build_status"
  fi
"""

METADATA_BUILD_BLOCK = """  local store_path
  local build_status
  if store_path=$(cmd_build "${build_args[@]}"); then
    :
  else
    build_status=$?
    return "$build_status"
  fi
"""

DEPRECATED_WORKFLOW_MARKERS = (
    "cachix-auth-token",
    "cachix-cache",
    "CACHIX_AUTH_TOKEN",
    "CACHIX_CACHE",
    "CACHIX_URL",
    "cachix push",
    "push-to-cache:",
    "vars.TRUSTED_PUBLIC_KEYS",
    "vars.SUBSTITUTERS",
)

FORBIDDEN_SETUP_WRITE_INPUTS = (
    "attic-token",
    "attic-cache",
    "attic-endpoint",
)


class ContractError(AssertionError):
    """Raised when a workflow or helper violates the Attic contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def indentation(line: str) -> int:
    return len(line) - len(line.lstrip(" "))


def setup_blocks(text: str, source: str) -> list[dict[str, str]]:
    """Return the ``with`` mapping for every shared setup-nix invocation."""

    lines = text.splitlines()
    blocks: list[dict[str, str]] = []
    for index, line in enumerate(lines):
        if SETUP_ACTION not in line:
            continue

        uses_indent = indentation(line)
        cursor = index + 1
        while cursor < len(lines) and not lines[cursor].strip():
            cursor += 1
        require(
            cursor < len(lines)
            and indentation(lines[cursor]) == uses_indent
            and lines[cursor].strip() == "with:",
            f"{source}:{index + 1}: setup-nix must have an adjacent with mapping",
        )

        fields: dict[str, str] = {}
        cursor += 1
        while cursor < len(lines):
            candidate = lines[cursor]
            if candidate.strip() and indentation(candidate) <= uses_indent:
                break
            if candidate.strip() and indentation(candidate) == uses_indent + 2:
                key, separator, value = candidate.strip().partition(":")
                require(separator == ":", f"{source}:{cursor + 1}: invalid setup input")
                require(
                    key not in fields,
                    f"{source}:{cursor + 1}: duplicate setup input {key}",
                )
                fields[key] = value.strip()
            cursor += 1
        blocks.append(fields)
    return blocks


def step_block(text: str, name: str, source: str) -> str:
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


def job_block(text: str, name: str, source: str) -> str:
    lines = text.splitlines()
    marker = f"{name}:"
    starts = [
        index
        for index, line in enumerate(lines)
        if indentation(line) == 2 and line.strip() == marker
    ]
    require(len(starts) == 1, f"{source}: expected exactly one job named {name!r}")
    start = starts[0]
    end = start + 1
    while end < len(lines):
        line = lines[end]
        if line.strip() and indentation(line) <= 2:
            break
        end += 1
    return "\n".join(lines[start:end])


def mapping_from_section(block: str, section: str, source: str) -> dict[str, str]:
    lines = block.splitlines()
    starts = [
        index for index, line in enumerate(lines) if line.strip() == f"{section}:"
    ]
    require(len(starts) == 1, f"{source}: expected one {section} mapping")
    start = starts[0]
    base_indent = indentation(lines[start])
    result: dict[str, str] = {}
    for line in lines[start + 1 :]:
        if line.strip() and indentation(line) <= base_indent:
            break
        if line.strip() and indentation(line) == base_indent + 2:
            key, separator, value = line.strip().partition(":")
            require(separator == ":", f"{source}: invalid {section} entry")
            require(key not in result, f"{source}: duplicate {section} key {key}")
            result[key] = value.strip()
    return result


def validate(workflows: dict[str, str], helper_text: str) -> int:
    """Validate source text and return the active setup-nix caller count."""

    actual_callers: dict[str, int] = {}
    total_calls = 0
    for name, text in sorted(workflows.items()):
        blocks = setup_blocks(text, name)
        if blocks:
            actual_callers[name] = len(blocks)
        total_calls += len(blocks)

        for marker in DEPRECATED_WORKFLOW_MARKERS:
            require(
                marker not in text, f"{name}: deprecated cache marker present: {marker}"
            )

        if name != "nix-ci.yml":
            for write_name in ("ATTIC_TOKEN", "ATTIC_CACHE", "ATTIC_ENDPOINT"):
                require(
                    write_name not in text,
                    f"{name}: unnecessary Attic write credential {write_name}",
                )

        for number, fields in enumerate(blocks, start=1):
            for key, value in READ_INPUTS.items():
                require(
                    fields.get(key) == value,
                    f"{name}: setup-nix call {number} must set {key} to {value}",
                )
            for forbidden in FORBIDDEN_SETUP_WRITE_INPUTS:
                require(
                    forbidden not in fields,
                    f"{name}: setup-nix call {number} unnecessarily receives {forbidden}",
                )

    require(
        actual_callers == EXPECTED_CALLERS,
        f"setup-nix caller inventory changed: {actual_callers}",
    )
    require(
        total_calls == 49, f"expected 49 active setup-nix calls, found {total_calls}"
    )

    nix_ci = workflows["nix-ci.yml"]
    publisher_names = (
        "Build and push devshell to Attic",
        "Build, push to Attic, and collect metadata",
    )
    publisher_blocks = []
    for publisher_name in publisher_names:
        block = step_block(nix_ci, publisher_name, "nix-ci.yml")
        publisher_blocks.append(block)
        env = mapping_from_section(block, "env", f"nix-ci.yml/{publisher_name}")
        require(
            env == NIX_CI_PUBLISH_ENV,
            f"nix-ci.yml/{publisher_name}: wrong Attic publisher env {env}",
        )

    metadata_publisher = publisher_blocks[1]
    for installable in (
        'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor"',
        '".#packages.${{ matrix.system }}.ah-agents"',
    ):
        require(
            metadata_publisher.count(installable) == 1,
            f"nix-ci.yml metadata publisher must retain {installable!r} exactly once",
        )
    require(
        "agent-harbor-cli" not in metadata_publisher,
        "nix-ci.yml metadata publisher must use the exported unified agent-harbor output",
    )

    non_publisher_nix_ci = nix_ci
    for block in publisher_blocks:
        non_publisher_nix_ci = non_publisher_nix_ci.replace(block, "", 1)
    for write_name in ("ATTIC_TOKEN", "ATTIC_CACHE", "ATTIC_ENDPOINT"):
        require(
            write_name not in non_publisher_nix_ci,
            f"nix-ci.yml: {write_name} escaped the two publisher steps",
        )

    require(
        nix_ci.count("ATTIC_TOKEN: ${{ secrets.ATTIC_TOKEN }}") == 2,
        "write token must reach exactly two steps",
    )
    require(
        nix_ci.count("ATTIC_CACHE: ${{ vars.ATTIC_CACHE }}") == 2,
        "cache name must reach exactly two steps",
    )
    require(
        nix_ci.count("ATTIC_ENDPOINT: ${{ vars.ATTIC_ENDPOINT }}") == 2,
        "endpoint must reach exactly two steps",
    )
    lint_job = job_block(workflows["ci.yml"], "lint", "ci.yml")
    contract_step = step_block(
        lint_job, "Verify Attic workflow contract", "ci.yml/lint"
    )
    contract_step_code = [
        line.strip()
        for line in contract_step.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]
    require(
        contract_step_code
        == [
            "- name: Verify Attic workflow contract",
            "run: just test-attic-workflow-contract",
        ],
        "CI lint job must execute the contract as an unmasked standalone step",
    )
    require(
        "continue-on-error" not in lint_job,
        "CI lint job must not allow the Attic contract to fail",
    )

    for marker in ("Cachix", "cachix", "CACHIX"):
        require(
            marker not in helper_text, f"nix-pkg-build helper still references {marker}"
        )
    required_helper_counts = {
        'local attic_cache="${ATTIC_CACHE:-}"': 2,
        'local cache_url="${ATTIC_SUBSTITUTER:-}"': 2,
        'if [[ -z "${ATTIC_TOKEN:-}" && "$no_push" == "false" ]]': 1,
        'error "ATTIC_TOKEN environment variable is required for Attic pushes"': 1,
        "printf '::add-mask::%s\\n' \"$ATTIC_TOKEN\"": 1,
        "nix shell --accept-flake-config nixpkgs#attic-client -c attic": 1,
        'login --set-default ci "$attic_endpoint" "$ATTIC_TOKEN"': 1,
        "push --jobs 1 --ignore-upstream-cache-filter": 1,
        '"$attic_cache" "${out_path_array[@]}"': 1,
    }
    for marker, expected_count in required_helper_counts.items():
        require(
            helper_text.count(marker) == expected_count,
            f"nix-pkg-build helper must contain {marker!r} exactly {expected_count} time(s)",
        )
    main_body = helper_text.split("main() {", 1)[1]
    require(
        MASK_BLOCK in main_body,
        "nix-pkg-build helper must retain the exact top-level mask guard",
    )
    mask_index = main_body.index("printf '::add-mask::%s\\n' \"$ATTIC_TOKEN\"")
    dispatch_index = main_body.index('case "$command" in')
    require(
        mask_index < dispatch_index,
        "nix-pkg-build helper must mask ATTIC_TOKEN before dispatch",
    )
    require(
        helper_text.count("$ATTIC_TOKEN") == 2,
        "ATTIC_TOKEN may only be masked and passed to login",
    )
    require(
        helper_text.count(NIX_BUILD_BLOCK) == 1,
        "nix-pkg-build helper must explicitly propagate Nix build failures",
    )
    require(
        helper_text.count(METADATA_BUILD_BLOCK) == 1,
        "metadata must explicitly propagate cmd_build failures",
    )

    return total_calls


def expect_rejected(workflows: dict[str, str], helper_text: str, label: str) -> None:
    try:
        validate(workflows, helper_text)
    except ContractError:
        return
    raise AssertionError(f"hostile mutation was accepted: {label}")


def source_mutation_tests(workflows: dict[str, str], helper_text: str) -> int:
    mutations = 0

    for name, expected_count in EXPECTED_CALLERS.items():
        for key, value in READ_INPUTS.items():
            needle = f"          {key}: {value}"
            start = 0
            for call_number in range(1, expected_count + 1):
                index = workflows[name].find(needle, start)
                require(
                    index >= 0,
                    f"test fixture could not find {name} call {call_number} {key}",
                )
                mutated = copy.deepcopy(workflows)
                mutated[name] = (
                    workflows[name][:index] + workflows[name][index + len(needle) :]
                )
                expect_rejected(
                    mutated, helper_text, f"remove {name} call {call_number} {key}"
                )
                mutations += 1
                start = index + len(needle)

    first_name = next(iter(EXPECTED_CALLERS))
    first_text = workflows[first_name]
    for marker in (
        "cachix-auth-token: ${{ secrets.CACHIX_AUTH_TOKEN }}",
        "cachix-cache: ${{ vars.CACHIX_CACHE }}",
        "push-to-cache: true",
        "attic-token: ${{ secrets.ATTIC_TOKEN }}",
        "attic-cache: ${{ vars.ATTIC_CACHE }}",
        "attic-endpoint: ${{ vars.ATTIC_ENDPOINT }}",
    ):
        mutated = copy.deepcopy(workflows)
        anchor = "          trusted-public-keys:"
        mutated[first_name] = first_text.replace(
            anchor, f"          {marker}\n{anchor}", 1
        )
        expect_rejected(mutated, helper_text, f"inject {marker}")
        mutations += 1

    for publisher_name in (
        "Build and push devshell to Attic",
        "Build, push to Attic, and collect metadata",
    ):
        for key, value in NIX_CI_PUBLISH_ENV.items():
            mutated = copy.deepcopy(workflows)
            original = mutated["nix-ci.yml"]
            publisher = step_block(original, publisher_name, "nix-ci.yml")
            needle = f"          {key}: {value}"
            require(
                needle in publisher,
                f"test fixture could not find publisher field {key}",
            )
            mutated_publisher = publisher.replace(needle, "", 1)
            mutated["nix-ci.yml"] = original.replace(publisher, mutated_publisher, 1)
            expect_rejected(mutated, helper_text, f"remove {publisher_name} {key}")
            mutations += 1

    mutated = copy.deepcopy(workflows)
    mutated["nix-ci.yml"] = mutated["nix-ci.yml"].replace(
        "      - name: Download all build metadata",
        "      - name: Leak writer credential\n"
        "        env:\n"
        "          ATTIC_TOKEN: ${{ secrets.ATTIC_TOKEN }}\n"
        "        run: true\n\n"
        "      - name: Download all build metadata",
        1,
    )
    expect_rejected(mutated, helper_text, "leak writer token outside publisher steps")
    mutations += 1

    for needle, replacement, label in (
        (
            'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor"',
            'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor-cli"',
            "restore unexported Linux installer output",
        ),
        (
            '".#packages.${{ matrix.system }}.ah-agents"',
            '".#ah-agents"',
            "weaken qualified agents installable",
        ),
    ):
        mutated = copy.deepcopy(workflows)
        require(needle in mutated["nix-ci.yml"], f"mutation fixture missed {label}")
        mutated["nix-ci.yml"] = mutated["nix-ci.yml"].replace(needle, replacement, 1)
        expect_rejected(mutated, helper_text, label)
        mutations += 1

    for replacement, label in (
        ("", "remove Attic login"),
        ("login --set-default wrong", "weaken exact Attic login"),
    ):
        needle = 'login --set-default ci "$attic_endpoint" "$ATTIC_TOKEN"'
        expect_rejected(workflows, helper_text.replace(needle, replacement, 1), label)
        mutations += 1

    mask_line = "      printf '::add-mask::%s\\n' \"$ATTIC_TOKEN\""
    expect_rejected(
        workflows, helper_text.replace(mask_line, "", 1), "remove token masking"
    )
    mutations += 1

    require(MASK_BLOCK in helper_text, "test fixture could not find masking block")
    without_mask = helper_text.replace(MASK_BLOCK, "", 1)
    dispatch_line = '  case "$command" in\n'
    require(dispatch_line in without_mask, "test fixture could not find main dispatch")
    reordered_mask = without_mask.replace(dispatch_line, dispatch_line + MASK_BLOCK, 1)
    expect_rejected(workflows, reordered_mask, "move token masking after dispatch")
    mutations += 1

    extra_echo = helper_text.replace(
        MASK_BLOCK, MASK_BLOCK + '  echo "$ATTIC_TOKEN"\n', 1
    )
    expect_rejected(workflows, extra_echo, "echo token after masking")
    mutations += 1

    for needle, replacement, label in (
        (
            "push --jobs 1 --ignore-upstream-cache-filter",
            "push --jobs 1",
            "drop upstream filter",
        ),
        (
            '"$attic_cache" "${out_path_array[@]}"',
            '"$attic_cache"',
            "drop output paths",
        ),
        (
            'local attic_cache="${ATTIC_CACHE:-}"',
            'local attic_cache=""',
            "ignore cache env",
        ),
        (
            'local cache_url="${ATTIC_SUBSTITUTER:-}"',
            'local cache_url=""',
            "ignore substituter env",
        ),
    ):
        expect_rejected(workflows, helper_text.replace(needle, replacement, 1), label)
        mutations += 1

    for needle, replacement, label in (
        (
            NIX_BUILD_BLOCK,
            "  local out_paths\n"
            '  out_paths=$(nix build -L "$flake_output" --no-link --print-out-paths)\n',
            "remove explicit Nix build failure propagation",
        ),
        (
            METADATA_BUILD_BLOCK,
            '  local store_path\n  store_path=$(cmd_build "${build_args[@]}")\n',
            "remove explicit metadata build failure propagation",
        ),
    ):
        require(needle in helper_text, f"mutation fixture missed {label}")
        expect_rejected(workflows, helper_text.replace(needle, replacement, 1), label)
        mutations += 1

    mutated = copy.deepcopy(workflows)
    mutated["ci.yml"] = mutated["ci.yml"].replace(
        "run: just test-attic-workflow-contract", "run: true", 1
    )
    expect_rejected(mutated, helper_text, "remove CI execution")
    mutations += 1
    return mutations


def write_executable(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


def run_helper(
    fake_bin: Path,
    nix_log: Path,
    *arguments: str,
    env_updates: dict[str, str] | None = None,
    helper_path: Path = HELPER_PATH,
) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(
        {
            "PATH": f"{fake_bin}{os.pathsep}{env['PATH']}",
            "TEST_NIX_LOG": str(nix_log),
            "TEST_ATTIC_LOG": str(nix_log.with_name("attic.log")),
            "TEST_CURL_LOG": str(nix_log.with_name("curl.log")),
            "TEST_EVENT_LOG": str(nix_log.with_name("events.log")),
            "NO_COLOR": "1",
        }
    )
    for name in (
        "ATTIC_TOKEN",
        "ATTIC_CACHE",
        "ATTIC_ENDPOINT",
        "ATTIC_SUBSTITUTER",
        "GITHUB_ACTIONS",
        "BASH_ENV",
        "AH_PLATFORM_DIR",
        "TEST_NIX_BUILD_EXIT",
        "TEST_NIX_SINGLE_OUTPUT",
    ):
        env.pop(name, None)
    if env_updates:
        env.update(env_updates)
    return subprocess.run(
        [str(helper_path), *arguments],
        cwd=ROOT,
        env=env,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )


def executable_helper_tests() -> int:
    cases = 0
    with tempfile.TemporaryDirectory(prefix="ah-attic-contract-") as temp_name:
        temp = Path(temp_name)
        fake_bin = temp / "bin"
        fake_bin.mkdir()
        nix_log = temp / "nix.log"

        write_executable(
            fake_bin / "nix",
            """#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "$TEST_NIX_LOG"
printf 'nix:%s\\n' "$*" >> "$TEST_EVENT_LOG"
case "${1:-}" in
  build)
    if [[ -n "${TEST_NIX_BUILD_EXIT:-}" ]]; then
      exit "$TEST_NIX_BUILD_EXIT"
    fi
    if [[ -n "${TEST_NIX_SINGLE_OUTPUT:-}" ]]; then
      printf '%s\\n' /nix/store/aaaaaaaa-first
    else
      printf '%s\\n' /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second
    fi
    ;;
  eval)
    case "$*" in
      *x86_64-linux*) printf '%s\\n' /nix/store/cccccccc-linux ;;
      *aarch64-darwin*) printf '%s\\n' /nix/store/dddddddd-darwin ;;
      *) exit 96 ;;
    esac
    ;;
  path-info)
    if [[ " $* " == *" -rSh "* ]]; then
      printf '/nix/store/aaaaaaaa-first 196.7 MiB\\n'
    elif [[ " $* " == *" -r "* ]]; then
      printf '%s\\n' /nix/store/dependency /nix/store/aaaaaaaa-first
    fi
    ;;
  shell)
    while [[ $# -gt 0 && "$1" != "-c" ]]; do
      shift
    done
    [[ "${1:-}" == "-c" ]]
    shift
    exec "$@"
    ;;
  *)
    printf 'unexpected fake nix invocation: %s\\n' "$*" >&2
    exit 97
    ;;
esac
""",
        )
        write_executable(
            fake_bin / "attic",
            """#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "$TEST_ATTIC_LOG"
printf 'attic:%s\\n' "$*" >> "$TEST_EVENT_LOG"
""",
        )
        write_executable(
            fake_bin / "curl",
            """#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "$TEST_CURL_LOG"
printf 'curl:%s\\n' "$*" >> "$TEST_EVENT_LOG"
printf 'StorePath: /nix/store/aaaaaaaa-first\\nNarSize: 1048576\\nFileSize: 524288\\n'
""",
        )

        attic_log = temp / "attic.log"
        curl_log = temp / "curl.log"
        event_log = temp / "events.log"
        publisher_env = {
            "ATTIC_TOKEN": "contract-secret",
            "ATTIC_CACHE": "agent-harbor",
            "ATTIC_ENDPOINT": "https://attic.example/",
            "ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor",
            "GITHUB_ACTIONS": "true",
            "TEST_ATTIC_LOG": str(attic_log),
            "TEST_CURL_LOG": str(curl_log),
            "TEST_EVENT_LOG": str(event_log),
        }

        def reset_fake_logs() -> None:
            for log_path in (nix_log, attic_log, curl_log, event_log):
                log_path.write_text("", encoding="utf-8")

        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "build",
            ".#packages.x86_64-linux.agent-harbor",
            env_updates=publisher_env,
        )
        require(result.returncode == 0, f"build helper failed: {result.stderr}")
        require(
            result.stdout.splitlines()[1:]
            == ["/nix/store/aaaaaaaa-first", "/nix/store/bbbbbbbb-second"],
            f"build helper returned wrong paths: {result.stdout!r}",
        )
        log_lines = nix_log.read_text(encoding="utf-8").splitlines()
        require(
            log_lines
            == [
                "build -L .#packages.x86_64-linux.agent-harbor --no-link --print-out-paths",
                "shell --accept-flake-config nixpkgs#attic-client -c attic login --set-default ci https://attic.example/ contract-secret",
                "shell --accept-flake-config nixpkgs#attic-client -c attic push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second",
            ],
            f"build helper executed unexpected commands: {log_lines}",
        )
        attic_lines = attic_log.read_text(encoding="utf-8").splitlines()
        require(
            attic_lines
            == [
                "login --set-default ci https://attic.example/ contract-secret",
                "push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second",
            ],
            f"build helper executed unexpected Attic commands: {attic_lines}",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.agent-harbor --no-link --print-out-paths",
                "nix:shell --accept-flake-config nixpkgs#attic-client -c attic login --set-default ci https://attic.example/ contract-secret",
                "attic:login --set-default ci https://attic.example/ contract-secret",
                "nix:shell --accept-flake-config nixpkgs#attic-client -c attic push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second",
                "attic:push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second",
            ],
            "build helper must execute build -> login -> synchronous multi-output push",
        )
        require(
            curl_log.read_text(encoding="utf-8") == "",
            "direct build unexpectedly queried narinfo",
        )
        require(
            result.stdout.count("contract-secret") == 1
            and result.stdout.splitlines()[0] == "::add-mask::contract-secret"
            and "contract-secret" not in result.stderr,
            "Actions build must only expose ATTIC_TOKEN through the add-mask protocol",
        )
        cases += 1

        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "build",
            ".#packages.x86_64-linux.agent-harbor",
            env_updates={**publisher_env, "TEST_NIX_BUILD_EXIT": "42"},
        )
        require(
            result.returncode == 42,
            f"direct build did not propagate Nix exit 42: {result.returncode}",
        )
        require(
            result.stdout.splitlines() == ["::add-mask::contract-secret"],
            f"failed Actions build emitted unexpected stdout: {result.stdout!r}",
        )
        require(
            "Nix build failed for .#packages.x86_64-linux.agent-harbor" in result.stderr
            and "Pushing to Attic" not in result.stderr,
            f"failed build continued after Nix failure: {result.stderr!r}",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.agent-harbor --no-link --print-out-paths"
            ],
            "failed direct build must stop before login, push, curl, or stats",
        )
        require(
            attic_log.read_text(encoding="utf-8") == ""
            and curl_log.read_text(encoding="utf-8") == "",
            "failed direct build performed a post-build cache side effect",
        )
        cases += 1

        reset_fake_logs()
        non_actions_env = dict(publisher_env)
        non_actions_env.pop("GITHUB_ACTIONS")
        result = run_helper(
            fake_bin,
            nix_log,
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=non_actions_env,
        )
        require(
            result.returncode == 0, f"non-Actions build helper failed: {result.stderr}"
        )
        require(
            "contract-secret" not in result.stdout + result.stderr,
            "non-Actions build helper echoed ATTIC_TOKEN",
        )
        cases += 1

        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "build",
            "--no-push",
            ".#agent-harbor",
        )
        require(result.returncode == 0, f"no-push helper failed: {result.stderr}")
        require(
            nix_log.read_text(encoding="utf-8").count("\n") == 1,
            "no-push must only build",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == ["nix:build -L .#agent-harbor --no-link --print-out-paths"],
            "bare package shorthand must pass through unchanged without Attic or curl",
        )
        require(
            attic_log.read_text(encoding="utf-8") == ""
            and curl_log.read_text(encoding="utf-8") == "",
            "no-push build contacted a cache",
        )
        require(
            "contract-secret" not in result.stdout + result.stderr,
            "no-push helper echoed ATTIC_TOKEN",
        )
        cases += 1

        for missing_name in ("ATTIC_TOKEN", "ATTIC_CACHE"):
            env = dict(publisher_env)
            env.pop(missing_name)
            reset_fake_logs()
            result = run_helper(
                fake_bin,
                nix_log,
                "build",
                ".#packages.x86_64-linux.default",
                env_updates=env,
            )
            require(result.returncode != 0, f"helper accepted missing {missing_name}")
            require(
                nix_log.read_text(encoding="utf-8") == "",
                f"helper built before rejecting missing {missing_name}",
            )
            require(
                event_log.read_text(encoding="utf-8") == ""
                and attic_log.read_text(encoding="utf-8") == ""
                and curl_log.read_text(encoding="utf-8") == "",
                f"helper performed side effects before rejecting missing {missing_name}",
            )
            cases += 1

        metadata_path = temp / "metadata.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--wait",
            "0",
            "--output",
            str(metadata_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={**publisher_env, "TEST_NIX_SINGLE_OUTPUT": "1"},
        )
        require(result.returncode == 0, f"metadata helper failed: {result.stderr}")
        metadata = metadata_path.read_text(encoding="utf-8")
        require(
            '"narinfo_url": "https://attic.example/agent-harbor/aaaaaaaa.narinfo"'
            in metadata,
            f"metadata used wrong cache URL: {metadata}",
        )
        require(
            '"nar_size": "1.0MiB"' in metadata, f"metadata missed NarSize: {metadata}"
        )
        require(
            '"file_size": "512.0KiB"' in metadata,
            f"metadata missed FileSize: {metadata}",
        )
        require(
            result.stdout.count("contract-secret") == 1
            and result.stdout.splitlines()[0] == "::add-mask::contract-secret"
            and "contract-secret" not in result.stderr,
            "Actions metadata must only expose ATTIC_TOKEN through the add-mask protocol",
        )
        require(
            curl_log.read_text(encoding="utf-8").splitlines()
            == ["-sL https://attic.example/agent-harbor/aaaaaaaa.narinfo"],
            "metadata queried the wrong narinfo URL or curl flags",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.ah-agents --no-link --print-out-paths",
                "nix:shell --accept-flake-config nixpkgs#attic-client -c attic login --set-default ci https://attic.example/ contract-secret",
                "attic:login --set-default ci https://attic.example/ contract-secret",
                "nix:shell --accept-flake-config nixpkgs#attic-client -c attic push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first",
                "attic:push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first",
                "curl:-sL https://attic.example/agent-harbor/aaaaaaaa.narinfo",
                "nix:path-info -rSh /nix/store/aaaaaaaa-first",
                "nix:path-info -r /nix/store/aaaaaaaa-first",
            ],
            "metadata must collect narinfo and closure stats only after the synchronous push",
        )
        cases += 1

        failed_metadata_path = temp / "metadata-build-failed.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--wait",
            "0",
            "--output",
            str(failed_metadata_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={**publisher_env, "TEST_NIX_BUILD_EXIT": "43"},
        )
        require(
            result.returncode == 43,
            f"metadata did not propagate Nix exit 43: {result.returncode}",
        )
        require(
            not failed_metadata_path.exists(),
            "metadata wrote an artifact after the package build failed",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.ah-agents --no-link --print-out-paths"
            ],
            "failed metadata build must stop before login, push, curl, or stats",
        )
        require(
            attic_log.read_text(encoding="utf-8") == ""
            and curl_log.read_text(encoding="utf-8") == ""
            and "Pushing to Attic" not in result.stderr,
            "failed metadata build performed a post-build side effect",
        )
        cases += 1

        no_push_metadata_path = temp / "metadata-no-push.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--no-push",
            "--wait",
            "0",
            "--output",
            str(no_push_metadata_path),
            ".#packages.x86_64-linux.default",
            env_updates={
                "ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor",
                "TEST_NIX_SINGLE_OUTPUT": "1",
            },
        )
        require(result.returncode == 0, f"no-push metadata failed: {result.stderr}")
        require(
            "contract-secret" not in result.stdout + result.stderr,
            "no-push metadata emitted a write token",
        )
        require(
            attic_log.read_text(encoding="utf-8") == "",
            "no-push metadata invoked Attic",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.default --no-link --print-out-paths",
                "curl:-sL https://attic.example/agent-harbor/aaaaaaaa.narinfo",
                "nix:path-info -rSh /nix/store/aaaaaaaa-first",
                "nix:path-info -r /nix/store/aaaaaaaa-first",
            ],
            "no-push metadata must build and collect stats without an Attic write",
        )
        cases += 1

        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "stats",
            "/nix/store/aaaaaaaa-first",
            env_updates={"ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor/"},
        )
        require(result.returncode == 0, f"stats helper failed: {result.stderr}")
        require(
            result.stdout.splitlines()
            == [
                "pkg_narinfo_url=https://attic.example/agent-harbor/aaaaaaaa.narinfo",
                "pkg_nar_size=1.0MiB",
                "pkg_file_size=512.0KiB",
                "pkg_closure_size=196.7 MiB",
                "pkg_closure_count=2",
            ],
            f"stats helper returned unexpected output: {result.stdout!r}",
        )
        require(
            curl_log.read_text(encoding="utf-8").splitlines()
            == ["-sL https://attic.example/agent-harbor/aaaaaaaa.narinfo"],
            "stats queried the wrong narinfo URL or curl flags",
        )
        cases += 1

        reset_fake_logs()
        result = run_helper(fake_bin, nix_log, "stats", "/nix/store/aaaaaaaa-first")
        require(
            result.returncode != 0, "stats helper accepted a missing Attic substituter"
        )
        require(
            nix_log.read_text(encoding="utf-8") == "",
            "stats helper queried Nix before validating the cache URL",
        )
        cases += 1

        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "eval",
            "--platforms",
            "x86_64-linux,aarch64-darwin",
            "--output-format",
            "json",
            ".#packages.{system}.ah",
        )
        require(result.returncode == 0, f"eval helper failed: {result.stderr}")
        evaluated = json.loads(result.stdout)
        require(
            evaluated["x86_64-linux"] == "/nix/store/cccccccc-linux"
            and evaluated["aarch64-darwin"] == "/nix/store/dddddddd-darwin",
            f"eval helper returned wrong non-cache output: {evaluated}",
        )
        require(
            attic_log.read_text(encoding="utf-8") == ""
            and curl_log.read_text(encoding="utf-8") == "",
            "eval helper unexpectedly contacted Attic",
        )
        cases += 1

        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "comment",
            "--format",
            "summary",
            "--job-status",
            "build=success",
            str(metadata_path),
        )
        require(result.returncode == 0, f"comment helper failed: {result.stderr}")
        require(
            "## Nix CI Results" in result.stdout
            and "| build | success |" in result.stdout
            and "https://attic.example/agent-harbor/aaaaaaaa.narinfo" in result.stdout,
            "comment helper did not preserve metadata summary behavior",
        )
        require(
            event_log.read_text(encoding="utf-8") == "",
            "comment helper unexpectedly contacted Nix or a cache",
        )
        cases += 1

        for command in ("eval", "comment"):
            reset_fake_logs()
            result = run_helper(fake_bin, nix_log, command, "--help")
            require(
                result.returncode == 0, f"{command} help regressed: {result.stderr}"
            )
            require(
                nix_log.read_text(encoding="utf-8") == "",
                f"{command} help unexpectedly invoked Nix",
            )
            cases += 1

    return cases


def executable_mutation_tests() -> int:
    """Execute hostile helper variants and prove the behavioral oracle rejects them."""

    mutations = 0
    helper_text = HELPER_PATH.read_text(encoding="utf-8")
    with tempfile.TemporaryDirectory(prefix="ah-attic-mutations-") as temp_name:
        temp = Path(temp_name)
        fake_bin = temp / "bin"
        fake_bin.mkdir()
        nix_log = temp / "nix.log"
        attic_log = temp / "attic.log"
        curl_log = temp / "curl.log"
        event_log = temp / "events.log"

        write_executable(
            fake_bin / "nix",
            """#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "$TEST_NIX_LOG"
printf 'nix:%s\\n' "$*" >> "$TEST_EVENT_LOG"
case "${1:-}" in
  build)
    if [[ -n "${TEST_NIX_BUILD_EXIT:-}" ]]; then
      exit "$TEST_NIX_BUILD_EXIT"
    fi
    printf '%s\\n' /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second
    ;;
  path-info)
    if [[ " $* " == *" -rSh "* ]]; then
      printf '/nix/store/aaaaaaaa-first 196.7 MiB\\n'
    elif [[ " $* " == *" -r "* ]]; then
      printf '%s\\n' /nix/store/dependency /nix/store/aaaaaaaa-first
    fi
    ;;
  shell)
    while [[ $# -gt 0 && "$1" != "-c" ]]; do
      shift
    done
    [[ "${1:-}" == "-c" ]]
    shift
    exec "$@"
    ;;
  *)
    exit 97
    ;;
esac
""",
        )
        write_executable(
            fake_bin / "attic",
            """#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "$TEST_ATTIC_LOG"
printf 'attic:%s\\n' "$*" >> "$TEST_EVENT_LOG"
""",
        )
        write_executable(
            fake_bin / "curl",
            """#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "$TEST_CURL_LOG"
printf 'curl:%s\\n' "$*" >> "$TEST_EVENT_LOG"
printf 'StorePath: /nix/store/aaaaaaaa-first\\nNarSize: 1048576\\nFileSize: 524288\\n'
""",
        )

        publisher_env = {
            "ATTIC_TOKEN": "contract-secret",
            "ATTIC_CACHE": "agent-harbor",
            "ATTIC_ENDPOINT": "https://attic.example/",
            "ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor",
            "GITHUB_ACTIONS": "true",
        }

        def reset_fake_logs() -> None:
            for log_path in (nix_log, attic_log, curl_log, event_log):
                log_path.write_text("", encoding="utf-8")

        def run_mutant(
            mutant: str,
            *arguments: str,
            env_updates: dict[str, str] | None = None,
        ) -> subprocess.CompletedProcess[str]:
            mutant_path = temp / f"mutant-{mutations}.sh"
            write_executable(mutant_path, mutant)
            reset_fake_logs()
            return run_helper(
                fake_bin,
                nix_log,
                *arguments,
                env_updates=env_updates,
                helper_path=mutant_path,
            )

        cache_guard = """  if [[ -z "$attic_cache" && "$no_push" == "false" ]]; then
    error "ATTIC_CACHE environment variable or --cache option is required"
    return 1
  fi

"""
        require(cache_guard in helper_text, "mutation fixture missed cache guard")
        env = dict(publisher_env)
        env.pop("ATTIC_CACHE")
        run_mutant(
            helper_text.replace(cache_guard, "", 1),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=env,
        )
        require(
            nix_log.read_text(encoding="utf-8") != "",
            "removing the cache guard did not demonstrate a pre-build validation regression",
        )
        mutations += 1

        token_guard = """  if [[ -z "${ATTIC_TOKEN:-}" && "$no_push" == "false" ]]; then
    error "ATTIC_TOKEN environment variable is required for Attic pushes"
    return 1
  fi

"""
        require(token_guard in helper_text, "mutation fixture missed token guard")
        env = dict(publisher_env)
        env.pop("ATTIC_TOKEN")
        run_mutant(
            helper_text.replace(token_guard, "", 1),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=env,
        )
        require(
            nix_log.read_text(encoding="utf-8") != "",
            "removing the token guard did not demonstrate a pre-build validation regression",
        )
        mutations += 1

        unguarded_nix_build = (
            "  local out_paths\n"
            '  out_paths=$(nix build -L "$flake_output" --no-link --print-out-paths)\n'
        )
        require(
            NIX_BUILD_BLOCK in helper_text, "mutation fixture missed Nix build guard"
        )
        unguarded_metadata_build = (
            '  local store_path\n  store_path=$(cmd_build "${build_args[@]}")\n'
        )
        require(
            METADATA_BUILD_BLOCK in helper_text,
            "mutation fixture missed metadata build guard",
        )
        result = run_mutant(
            helper_text.replace(NIX_BUILD_BLOCK, unguarded_nix_build, 1).replace(
                METADATA_BUILD_BLOCK, unguarded_metadata_build, 1
            ),
            "metadata",
            "--wait",
            "0",
            "--output",
            str(temp / "mutant-failed-metadata.json"),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={**publisher_env, "TEST_NIX_BUILD_EXIT": "43"},
        )
        require(
            result.returncode != 43 and "Pushing to Attic" in result.stderr,
            "removing both build guards did not mask and continue after exit 43",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.ah-agents --no-link --print-out-paths"
            ],
            "metadata build-guard mutant produced an unexpected event trace",
        )
        mutations += 1

        login_line = (
            '    "${attic[@]}" login --set-default ci '
            '"$attic_endpoint" "$ATTIC_TOKEN"\n'
        )
        push_block = """    "${attic[@]}" push --jobs 1 --ignore-upstream-cache-filter \\
      "$attic_cache" "${out_path_array[@]}"
"""
        require(
            login_line + push_block in helper_text,
            "mutation fixture missed ordered login/push block",
        )

        result = run_mutant(
            helper_text.replace(login_line, "", 1),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        require(
            result.returncode == 0
            and "attic:login " not in event_log.read_text(encoding="utf-8"),
            "removing login did not produce the expected behavioral violation",
        )
        mutations += 1

        result = run_mutant(
            helper_text.replace(push_block, "", 1),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        require(
            result.returncode == 0
            and "attic:push " not in event_log.read_text(encoding="utf-8"),
            "removing push did not produce the expected behavioral violation",
        )
        mutations += 1

        result = run_mutant(
            helper_text.replace(login_line + push_block, push_block + login_line, 1),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        events = event_log.read_text(encoding="utf-8")
        require(
            result.returncode == 0
            and events.index("attic:push ") < events.index("attic:login "),
            "reordering push before login did not produce the expected behavioral violation",
        )
        mutations += 1

        result = run_mutant(
            helper_text.replace(
                '"$attic_cache" "${out_path_array[@]}"',
                '"$attic_cache" "${out_path_array[0]}"',
                1,
            ),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        push_event = next(
            line
            for line in event_log.read_text(encoding="utf-8").splitlines()
            if line.startswith("attic:push ")
        )
        require(
            result.returncode == 0
            and "/nix/store/aaaaaaaa-first" in push_event
            and "/nix/store/bbbbbbbb-second" not in push_event,
            "weakening multi-output push did not produce the expected behavioral violation",
        )
        mutations += 1

        mask_line = "      printf '::add-mask::%s\\n' \"$ATTIC_TOKEN\"\n"
        require(mask_line in helper_text, "mutation fixture missed mask command")
        require(
            MASK_BLOCK in helper_text, "mutation fixture missed top-level mask block"
        )
        result = run_mutant(
            helper_text.replace(MASK_BLOCK, "", 1),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        require(
            result.returncode == 0 and "::add-mask::" not in result.stdout,
            "removing token masking did not produce the expected behavioral violation",
        )
        mutations += 1

        without_mask = helper_text.replace(MASK_BLOCK, "", 1)
        main_end = '\n}\n\nmain "$@"\n'
        require(main_end in without_mask, "mutation fixture missed main function end")
        reordered_mask = without_mask.replace(
            main_end, f'\n{MASK_BLOCK}}}\n\nmain "$@"\n', 1
        )
        result = run_mutant(
            reordered_mask,
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        require(
            result.returncode == 0
            and result.stdout.splitlines()[0] != "::add-mask::contract-secret"
            and result.stdout.splitlines()[-1] == "::add-mask::contract-secret",
            "moving masking after dispatch did not produce the expected behavioral violation",
        )
        mutations += 1

        result = run_mutant(
            helper_text.replace(
                mask_line, mask_line + '      echo "$ATTIC_TOKEN"\n', 1
            ),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        require(
            result.returncode == 0 and result.stdout.count("contract-secret") > 1,
            "adding a raw token echo did not produce the expected behavioral violation",
        )
        mutations += 1

        result = run_mutant(
            helper_text.replace(
                "push --jobs 1 --ignore-upstream-cache-filter", "push --jobs 1", 1
            ),
            "build",
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        push_event = next(
            line
            for line in event_log.read_text(encoding="utf-8").splitlines()
            if line.startswith("attic:push ")
        )
        require(
            result.returncode == 0
            and "--ignore-upstream-cache-filter" not in push_event,
            "weakening push flags did not produce the expected behavioral violation",
        )
        mutations += 1

        build_capture = METADATA_BUILD_BLOCK
        require(
            build_capture in helper_text,
            "mutation fixture missed metadata build capture",
        )
        early_stats = build_capture.replace(
            '  if store_path=$(cmd_build "${build_args[@]}"); then\n',
            '  curl -sL "${cache_url}/preflight.narinfo" >/dev/null\n'
            '  if store_path=$(cmd_build "${build_args[@]}"); then\n',
            1,
        )
        result = run_mutant(
            helper_text.replace(build_capture, early_stats, 1),
            "metadata",
            "--wait",
            "0",
            "--output",
            str(temp / "mutant-metadata.json"),
            ".#packages.x86_64-linux.default",
            env_updates=publisher_env,
        )
        require(
            result.returncode != 0
            or event_log.read_text(encoding="utf-8")
            .splitlines()[0]
            .startswith("curl:"),
            "moving a metadata cache query before push did not produce a behavioral violation",
        )
        mutations += 1

    return mutations


def executable_ci_runner_tests() -> int:
    """Prove the checked-in CI wrapper propagates contract failures."""

    wrapper_text = (ROOT / "tests" / "attic-workflow-contract-test").read_text(
        encoding="utf-8"
    )
    require("set -euo pipefail" in wrapper_text, "contract wrapper must fail closed")
    require(
        'python3 "${root}/tests/attic_workflow_contract.py" >"$log_file" 2>&1 || fail'
        in wrapper_text,
        "contract wrapper must route Python failure through fail",
    )

    with tempfile.TemporaryDirectory(prefix="ah-attic-runner-") as temp_name:
        temp = Path(temp_name)
        test_dir = temp / "tests"
        log_dir = temp / "logs"
        test_dir.mkdir()
        wrapper = test_dir / "attic-workflow-contract-test"
        test_program = test_dir / "attic_workflow_contract.py"
        write_executable(wrapper, wrapper_text)

        test_program.write_text(
            "import sys\nprint('intentional-contract-failure', file=sys.stderr)\n"
            "raise SystemExit(23)\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["AH_TEST_LOG_DIR"] = str(log_dir)
        failed = subprocess.run(
            [str(wrapper)],
            cwd=temp,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        require(failed.returncode != 0, "CI wrapper masked a contract failure")
        require(
            "Attic workflow contract regression failed; log:" in failed.stderr
            and " bytes)" in failed.stderr
            and "ok:" not in failed.stdout,
            "CI wrapper did not report the contract log path and size safely",
        )
        failure_logs = sorted(log_dir.glob("attic-workflow-contract.*.log"))
        require(len(failure_logs) == 1, "failing wrapper did not create one unique log")
        require(
            failure_logs[0].read_text(encoding="utf-8").strip()
            == "intentional-contract-failure",
            "failing wrapper did not retain the complete diagnostic log",
        )

        test_program.write_text(
            "print('intentional-contract-success')\n", encoding="utf-8"
        )
        passed = subprocess.run(
            [str(wrapper)],
            cwd=temp,
            env=env,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        require(passed.returncode == 0, f"CI wrapper success failed: {passed.stderr}")
        require(
            passed.stdout.strip()
            == "ok: active Nix workflows use the least-privilege Attic contract",
            "CI wrapper success output changed",
        )
        require(
            len(list(log_dir.glob("attic-workflow-contract.*.log"))) == 2,
            "wrapper reused a log instead of creating one per invocation",
        )

    return 2


def main() -> None:
    workflows = {
        path.name: path.read_text(encoding="utf-8")
        for path in WORKFLOW_DIR.glob("*.yml")
    }
    helper_text = HELPER_PATH.read_text(encoding="utf-8")
    callers = validate(workflows, helper_text)
    mutations = source_mutation_tests(workflows, helper_text)
    executable_cases = executable_helper_tests()
    executable_mutations = executable_mutation_tests()
    runner_cases = executable_ci_runner_tests()
    print(
        f"validated {callers} callers; rejected {mutations} source mutations and "
        f"{executable_mutations} executable mutations; ran {executable_cases} helper "
        f"cases and {runner_cases} CI runner cases"
    )


if __name__ == "__main__":
    main()
