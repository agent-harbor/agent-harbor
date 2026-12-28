#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Contract and executable regression tests for product Attic CI usage."""

from __future__ import annotations

import copy
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parents[1]
REAL_MKDIR = shutil.which("mkdir")
REAL_MKTEMP = shutil.which("mktemp")
REAL_MV = shutil.which("mv")
WORKFLOW_DIR = ROOT / ".github" / "workflows"
HELPER_PATH = ROOT / "scripts" / "nix-pkg-build.sh"
SETUP_ACTION = "uses: metacraft-labs/devops-modules/.github/setup-nix@dev"
# Named in failure messages so an author who has just added a workflow is told
# exactly which files to edit, instead of having to find these oracles first.
CONTRACT_FILE = "tests/attic_workflow_contract.py"
TOTAL_SIBLING = "tests/devops_modules_ci_contract.py"

# Every workflow that legitimately calls the shared setup-nix action, with its
# exact call count. The inventory is deliberately explicit rather than derived
# so that an UNREVIEWED new caller fails this contract and has to be justified.
# Each entry below was reviewed against the least-privilege shape enforced by
# READ_INPUTS / FORBIDDEN_SETUP_WRITE_INPUTS / DEPRECATED_WORKFLOW_MARKERS:
# read-only `trusted-public-keys` + `substituters`, no Attic write credential,
# and no retired Cachix marker.
# MEASURED 2026-11-27 at origin/agents ad93664c45, where all three changes below
# were already red -- this inventory had drifted from the workflows it describes:
#
#   * `ci.yml` 15 -> 14: one call was removed. The file's own rule covers this
#     direction -- "Removing calls narrows the reviewed surface; nothing new
#     needs review."
#   * `hub-hot-paths.yml` added (1): 69b801123b2 (2026-11-25) landed it without
#     touching this file. Its single call passes only `attic-token` (the
#     PULL-only ATTIC_PULL_TOKEN), `trusted-public-keys`, `substituters` and
#     `devshell` -- no `attic-cache`, no `attic-endpoint`, no retired Cachix
#     marker.
#   * `cloud-launcher-release.yml` added (1): its setup-nix call (line 188-193)
#     passes exactly that same read-only set, so it PASSES the review this
#     inventory records.
#
# Being a reviewed CALLER is independent of the single-writer rule below, and
# conflating the two is easy: that rule is about the write credential appearing
# anywhere in the file, and this workflow's PUSH STEP (not its setup-nix call)
# carries ATTIC_TOKEN. That is a genuine policy conflict which an agent cannot
# resolve -- widening write access to the shared binary cache needs a named
# human approval -- so it is filed in
# issues/2026-11-26-cloud-launcher-release-is-a-second-attic-cache-writer.org
# and this contract stays red on that ONE check until it is decided. The
# inventory is correct regardless of which way that goes, because under either
# option the workflow still calls setup-nix once with read-only inputs.
#
# Verified by excluding ONLY the write-credential check in a scratch copy:
# "validated 59 callers; rejected 299 source mutations and 22 executable
# mutations plus 15 retry mutations" -- so the three edits above are complete
# and nothing else in the inventory drifted.
EXPECTED_CALLERS = {
    "agent-version-matrix.yml": 2,
    "backstore-macos.yml": 1,
    "benchmarks.yml": 1,
    "ci.yml": 14,
    "cloud-adapter-mocks.yml": 1,
    "cloud-launcher-release.yml": 1,
    "computer-use-macos-executor.yml": 2,
    "ct-test-kit.yml": 1,
    "durable-ha-ci.yml": 2,
    "electron-tests.yml": 2,
    "fleet-pin-sign-macos.yml": 1,
    "fs-tests.yml": 2,
    "gui-tests.yml": 3,
    "hub-hot-paths.yml": 1,
    "migration-promotion-gate.yml": 1,
    "nix-ci.yml": 4,
    "packer-images.yml": 2,
    "publish-release.yml": 1,
    "release.yml": 7,
    "reusable-deploy-site.yml": 1,
    "sandbox-mutants.yml": 1,
    "sdk-release.yml": 1,
    "sync-openapi.yml": 1,
    "update-agent-versions.yml": 1,
    "vscode-extension-publish.yml": 1,
    "webui-tests.yml": 6,
}

# `attic-token` is the PULL-only credential (ATTIC_PULL_TOKEN): ephemeral
# runners carry no host Attic credential, so without it the private cache
# answers 401 and every devshell rebuilds from source. The push credential
# (ATTIC_TOKEN) stays confined to the two nix-ci.yml publishers' env.
READ_INPUTS = {
    "attic-token": "${{ secrets.ATTIC_PULL_TOKEN }}",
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

# The single-writer rule, and the ONE approved exception to it.
#
# Only a workflow named here may mention an Attic WRITE credential, and the
# value records the human approval that put it there -- widening write access
# to the shared binary cache is not an agent's call, so an entry without a
# dated, named approval is a defect in this file.
#
# Being listed is NOT permission to write anywhere in the file. Each writer
# also has a CONFINEMENT check in `validate` that pins the credentials to
# named steps with exact values and fails when one escapes them, so an
# "approved writer" never decays into an unchecked one. That confinement is
# why this is a reviewed set rather than the weakening an exemption usually
# is: adding a name here without a confinement block below would be the
# weakening, and `validate` fails closed on a name it has no block for.
APPROVED_ATTIC_WRITERS = {
    "nix-ci.yml": (
        "the shared cache's publisher: two named steps push the dev shell's "
        "input closure and the package closure. Confined below to those two "
        "steps, each credential reaching exactly two steps."
    ),
    "cloud-launcher-release.yml": (
        "specs/One-Click-Cloud-Launchers.md, 'Release Pipeline & "
        "Documentation' -> 'Secrets allow-list': the `oss-hub-images` job may "
        "hold the attic PUSH token (ATTIC_TOKEN), because the OSS Hub "
        "appliance images are deliberately NOT release assets -- only their "
        "SHA256SUMS are -- and a provider publisher fetches the image files "
        "from the cache. Amended 2026-11-26 (decision I; approved 2026-11-26 "
        "by operator, relayed by fm-mgr), which states the four-secret "
        "allow-list and says in terms that the job may hold a token with "
        "write permission when it is the attic push token. That allow-list is "
        "pinned independently by crates/ah-cloud-bootstrap/tests/"
        "cloud_launchers_validation.rs, which fails when any job names a "
        "secret outside it or when the secrets appear outside the image job. "
        "Confined below to the one publisher step, each credential reaching "
        "exactly one step."
    ),
}

# The launcher's publisher, addressed by job AND step name: the approval is of
# one step of one job, not of the file.
LAUNCHER_WORKFLOW = "cloud-launcher-release.yml"
LAUNCHER_PUBLISHER_JOB = "oss-hub-images"
LAUNCHER_PUBLISHER_STEP = "Build the images and push them to attic"

ATTIC_WRITE_NAMES = ("ATTIC_TOKEN", "ATTIC_CACHE", "ATTIC_ENDPOINT")

MASK_BLOCK = """  # Emit the documented workflow command before dispatch. Keeping it outside
  # cmd_build is important because cmd_metadata captures cmd_build's stdout as
  # the built store path.
  if [[ "$command" == "build" || "$command" == "metadata" ]]; then
    if [[ -n "${ATTIC_TOKEN:-}" ]]; then
      validate_attic_token "$ATTIC_TOKEN" || return
      if [[ -n "${GITHUB_ACTIONS:-}" ]]; then
        printf '::add-mask::%s\\n' "$ATTIC_TOKEN"
      fi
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

ATTIC_LOGIN_BLOCK = """    if "${attic[@]}" login --set-default ci "$attic_endpoint" "$ATTIC_TOKEN"; then
      :
    else
      attic_status=$?
      error "Attic login failed"
      return "$attic_status"
    fi
"""

ATTIC_PUSH_BLOCK = """    local max_attic_retries=3
    local attic_retry_delay=5
    local attic_pushed=0
    for ((attempt = 1; attempt <= max_attic_retries; attempt++)); do
      if "${attic[@]}" push --jobs 1 --ignore-upstream-cache-filter \\
        "$attic_cache" "${out_path_array[@]}"; then
        attic_pushed=1
        break
      else
        attic_status=$?
        if [[ $attempt -lt $max_attic_retries ]]; then
          warn "Attic push failed (attempt $attempt/$max_attic_retries with exit code $attic_status), retrying in ${attic_retry_delay}s..."
          sleep "$attic_retry_delay"
          attic_retry_delay=$((attic_retry_delay * 2))
        fi
      fi
    done
    if [[ $attic_pushed -ne 1 ]]; then
      error "Attic push failed after $max_attic_retries attempts"
      return "$attic_status"
    fi
"""

ATOMIC_PUBLICATION_BLOCK = """    local output_dir
    local staged_output
    local publish_status
    output_dir=$(dirname "$output_file")
    if mkdir -p -- "$output_dir"; then
      :
    else
      publish_status=$?
      error "Failed to create metadata directory for $output_file"
      return "$publish_status"
    fi
    if staged_output=$(mktemp "${output_file}.tmp.XXXXXX"); then
      :
    else
      publish_status=$?
      error "Failed to stage metadata for $output_file"
      return "$publish_status"
    fi
    if printf '%s\\n' "$json_output" >"$staged_output"; then
      :
    else
      publish_status=$?
      rm -f -- "$staged_output" || true
      error "Failed to write staged metadata for $output_file"
      return "$publish_status"
    fi
    if mv -- "$staged_output" "$output_file"; then
      :
    else
      publish_status=$?
      rm -f -- "$staged_output" || true
      error "Failed to publish metadata to $output_file"
      return "$publish_status"
    fi
"""

NARINFO_CURL_ARGS_BLOCK = """readonly -a NARINFO_CURL_ARGS=(
  --fail
  --silent
  --show-error
  --connect-timeout 10
  --max-time 30
)
"""

AUTHENTICATED_NARINFO_BLOCK = """    if
      printf 'Authorization: Bearer %s\\n' "$bearer_token" |
        curl "${NARINFO_CURL_ARGS[@]}" --output "$output_file" --header @- "$narinfo_url"
    then
"""

NARINFO_URL = "https://attic.example/agent-harbor/aaaaaaaa.narinfo"
CURL_BASE_ARGV = (
    "--fail",
    "--silent",
    "--show-error",
    "--connect-timeout",
    "10",
    "--max-time",
    "30",
)
CURL_BASE_ARGS = " ".join(CURL_BASE_ARGV)
CURL_AUTH_ARGS = (
    f"{CURL_BASE_ARGS} --output <narinfo-response> --header @- {NARINFO_URL}"
)
CURL_PUBLIC_ARGS = f"{CURL_BASE_ARGS} --output <narinfo-response> {NARINFO_URL}"
BEARER_STDIN = "Authorization: Bearer contract-secret"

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
    "attic-cache",
    "attic-endpoint",
)


# The one condition the package job of nix-ci.yml carries, compared character
# for character.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || "
    "github.event.pull_request.head.repo.full_name == github.repository"
)
PACKAGE_JOB_HEADER = f"  build-package:\n    if: {SAME_REPOSITORY}\n    strategy:\n"
PACKAGE_JOB_CONDITION_REFUSAL = (
    "nix-ci.yml build-package must carry exactly the same-repository condition"
)


class ContractError(AssertionError):
    """Raised when a workflow or helper violates the Attic contract."""


DEVSHELL_PUBLISHER_LINES = (
    '          ./scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default"',
    '          ./scripts/nix-pkg-build.sh build ".#devShells.${{ matrix.system }}.default.inputDerivation"',
)
DARWIN_RELEASE_CLOSURE_GUARD = (
    '          if [[ "${{ matrix.system }}" == "aarch64-darwin" ]]; then'
)
JUSTFILE_PATH = ROOT / "Justfile"
MACOS_RELEASE_SCRIPT = ROOT / "scripts" / "build-macos-electron-app.sh"
# A floor, not the oracle: the oracle is what the release recipes build. It
# stops a parser regression from turning the publication check into a no-op.
KNOWN_DARWIN_RELEASE_ATTRIBUTES = frozenset(
    {"ai-coding-agents", "sandbox-tools-portable", "onnxruntime-portable"}
)


def recipe_body(justfile: str, recipe: str) -> str:
    """Return the indented body of a Justfile recipe (header excluded)."""

    lines = justfile.splitlines()
    # `name params: deps`, not an assignment (`name := value`).
    header = re.compile(rf"^{re.escape(recipe)}(?: [^:=]*)?:(?!=)")
    starts = [index for index, line in enumerate(lines) if header.match(line)]
    require(len(starts) == 1, f"Justfile: expected exactly one recipe {recipe!r}")
    body = []
    for line in lines[starts[0] + 1 :]:
        if line and not line[0].isspace():
            break
        body.append(line)
    return "\n".join(body)


def darwin_release_attributes() -> list[str]:
    """Flake attributes the macOS release job builds through Nix.

    Derived from the source rather than listed, so an output added to a release
    recipe fails this contract until a permitted publisher pushes it: the
    `just` recipes `scripts/build-macos-electron-app.sh` runs, and each
    `ah_nix_build_rooted <root> .#<attribute>` they contain.
    """

    justfile = JUSTFILE_PATH.read_text(encoding="utf-8")
    script = MACOS_RELEASE_SCRIPT.read_text(encoding="utf-8")
    recipes = re.findall(r"^just ([a-z0-9-]+)\b", script, flags=re.MULTILINE)
    require(recipes, f"{MACOS_RELEASE_SCRIPT.name}: found no just recipes")
    attributes: list[str] = []
    for recipe in recipes:
        body = recipe_body(justfile, recipe)
        for attribute in re.findall(r"ah_nix_build_rooted \S+ \.#([A-Za-z0-9_-]+)", body):
            if attribute not in attributes:
                attributes.append(attribute)
    require(
        KNOWN_DARWIN_RELEASE_ATTRIBUTES <= set(attributes),
        f"darwin release-closure parser found {attributes}, missing some of "
        f"{sorted(KNOWN_DARWIN_RELEASE_ATTRIBUTES)}",
    )
    return attributes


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
            # YAML comments inside the with: mapping carry no input.
            if candidate.strip().startswith("#"):
                cursor += 1
                continue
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

        if name not in APPROVED_ATTIC_WRITERS:
            for write_name in ATTIC_WRITE_NAMES:
                require(
                    write_name not in text,
                    f"{name}: unnecessary Attic write credential {write_name}. "
                    f"Only an APPROVED_ATTIC_WRITERS entry in {CONTRACT_FILE} "
                    f"may name one, and an entry needs a dated, named human "
                    f"approval plus a confinement block in validate().",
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

    # The assertion itself is unchanged and still exact: any drift from the
    # reviewed inventory fails closed. Only the DIAGNOSTIC is elaborated. This
    # drift has broken `lint` three times in a row purely because the message
    # said what was wrong but not where to fix it -- the inventory lives in a
    # different repository area from the workflow that moved, so the author of
    # the workflow never sees it. Naming the file, the literal line to add, and
    # BOTH totals removes the guesswork without removing the check.
    if actual_callers != EXPECTED_CALLERS:
        detail = []
        for name, count in sorted(actual_callers.items()):
            if name not in EXPECTED_CALLERS:
                detail.append(
                    f"  NEW UNREVIEWED CALLER: {name} makes {count} setup-nix "
                    f"call(s).\n"
                    f"    REVIEW IT FIRST -- every call must pass only the "
                    f"read-only inputs "
                    f"{', '.join(sorted(READ_INPUTS))}, must NOT pass any of "
                    f"{', '.join(FORBIDDEN_SETUP_WRITE_INPUTS)}, and the file "
                    f"must contain no retired Cachix marker.\n"
                    f"    If, and only if, it passes that review, add this "
                    f'line to EXPECTED_CALLERS in {CONTRACT_FILE}:  "{name}": '
                    f"{count},"
                )
            elif EXPECTED_CALLERS[name] != count:
                was = EXPECTED_CALLERS[name]
                detail.append(
                    f"  CALL COUNT CHANGED: {name} went {was} -> {count}.\n"
                    f"    Review the {abs(count - was)} "
                    f"{'added' if count > was else 'removed'} call(s), then set "
                    f'"{name}": {count}, in EXPECTED_CALLERS in {CONTRACT_FILE}.'
                )
        for name, count in sorted(EXPECTED_CALLERS.items()):
            if name not in actual_callers:
                detail.append(
                    f"  CALLER GONE: {name} (expected {count} call(s)) no longer "
                    f"calls setup-nix.\n"
                    f"    Remove its line from EXPECTED_CALLERS in "
                    f"{CONTRACT_FILE}."
                )
        detail.append(
            f"  THEN update BOTH independent totals to {total_calls}:\n"
            f"    - `total_calls == {total_calls}` in {CONTRACT_FILE}\n"
            f"    - `EXPECTED_SETUP_CALLS = {total_calls}` in {TOTAL_SIBLING}\n"
            f"    Both are transcribed by hand on purpose (see below); updating "
            f"only one leaves this contract red."
        )
        raise ContractError(
            "setup-nix caller inventory changed:\n" + "\n".join(detail)
        )
    # Deliberately a literal rather than sum(EXPECTED_CALLERS.values()): the two
    # numbers are independent transcriptions of the same reviewed inventory, so
    # a typo in one of them cannot hide behind the other.
    require(
        total_calls == 61,
        f"expected 61 active setup-nix calls, found {total_calls}; update the "
        f"literal in {CONTRACT_FILE} and EXPECTED_SETUP_CALLS in {TOTAL_SIBLING}",
    )

    nix_ci = workflows["nix-ci.yml"]
    publisher_names = (
        "Build and push devshell to Attic",
        "Build and push package to Attic",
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

    # `nix print-dev-env`, which Setup Nix runs in every job that enters the dev
    # shell, needs the shell's BUILD inputs (packer, oq, reprobuild, ...), not
    # its `nix-shell` output: that output's runtime closure references none of
    # them. Release dry run 44885723023 rebuilt them for 1 h 55 min on m3 while
    # this publisher reported "Built and pushed to Attic" (issue
    # 2026-11-21-the-release-macos-job-rebuilds-its-dev-shell-...). The
    # inputDerivation's output references every input, so pushing it publishes
    # them. It must run for every matrix system, so it sits at the top level of
    # the run block rather than under a system condition.
    devshell_publisher = publisher_blocks[0]
    for devshell_line in DEVSHELL_PUBLISHER_LINES:
        require(
            devshell_publisher.splitlines().count(devshell_line) == 1,
            f"nix-ci.yml devshell publisher must run {devshell_line.strip()!r} "
            "exactly once, unconditionally, so every system publishes the dev "
            "shell's build inputs and not only its output",
        )

    package_publisher = publisher_blocks[1]
    # The macOS release builds these outputs in its recipes but holds only the
    # pull token, so a permitted publisher must push them or every release
    # rebuilds them (58 min in dry run 44885723023). The darwin package leg runs
    # on promotion PRs, the merge queue and `dev`.
    package_lines = package_publisher.splitlines()
    darwin_guard = DARWIN_RELEASE_CLOSURE_GUARD
    require(
        package_lines.count(darwin_guard) == 1,
        f"nix-ci.yml package publisher must guard the darwin release closure "
        f"with {darwin_guard.strip()!r} exactly once",
    )
    guard_index = package_lines.index(darwin_guard)
    guarded: list[str] = []
    for line in package_lines[guard_index + 1 :]:
        if line.strip() == "fi" and indentation(line) == indentation(darwin_guard):
            break
        guarded.append(line)
    else:
        raise ContractError("nix-ci.yml darwin release-closure guard has no closing fi")
    for attribute in darwin_release_attributes():
        line = (
            f"{' ' * (indentation(darwin_guard) + 2)}./scripts/nix-pkg-build.sh "
            f'build ".#packages.aarch64-darwin.{attribute}"'
        )
        require(
            guarded.count(line) == 1 and package_publisher.count(line) == 1,
            f"nix-ci.yml package publisher must push the macOS release output "
            f"{attribute!r} for aarch64-darwin exactly once, inside the darwin "
            f"guard: {line.strip()!r}",
        )
    # The job holds the cache's write token. It runs for a pull request only
    # when the pull request's branch is in this repository, and for every other
    # event. The key that follows is part of the comparison, so that a condition
    # continued on the next line is refused too.
    package_job = job_block(nix_ci, "build-package", "nix-ci.yml")
    conditions = [
        line
        for line in package_job.splitlines()
        if re.match(r"""    ["']?if["']?\s*:""", line)
    ]
    require(
        conditions == [f"    if: {SAME_REPOSITORY}"]
        and package_job.startswith(PACKAGE_JOB_HEADER),
        f"{PACKAGE_JOB_CONDITION_REFUSAL}, found {conditions!r}",
    )

    installable = 'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor"'
    require(
        package_publisher.count(installable) == 1,
        f"nix-ci.yml package publisher must retain {installable!r} exactly once",
    )
    require(
        "agent-harbor-cli" not in package_publisher,
        "nix-ci.yml package publisher must use the exported unified agent-harbor output",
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

    # The SECOND approved writer, confined the same way, and the reason
    # APPROVED_ATTIC_WRITERS is not a hole. The spec approves the push token
    # for one job and one step of it; without this block the entry would let
    # the credential appear anywhere in the file -- in a pull-request job, in
    # a second job, in a step that does not build an image -- which is exactly
    # the single-writer property the contract exists to hold. Every writer in
    # the set must have a block here, and the loop below fails closed on one
    # that does not, so the set cannot be widened by editing the dict alone.
    launcher = workflows[LAUNCHER_WORKFLOW]
    launcher_job = job_block(launcher, LAUNCHER_PUBLISHER_JOB, LAUNCHER_WORKFLOW)
    launcher_source = f"{LAUNCHER_WORKFLOW}/{LAUNCHER_PUBLISHER_JOB}"
    # Addressed through the JOB block, not the file: a step of this name added
    # to a different job would not satisfy the lookup, and a second step of
    # this name inside the job makes `step_block` refuse.
    launcher_publisher = step_block(
        launcher_job, LAUNCHER_PUBLISHER_STEP, launcher_source
    )
    launcher_env = mapping_from_section(
        launcher_publisher, "env", f"{launcher_source}/{LAUNCHER_PUBLISHER_STEP}"
    )
    require(
        launcher_env == NIX_CI_PUBLISH_ENV,
        f"{launcher_source}/{LAUNCHER_PUBLISHER_STEP}: wrong Attic publisher "
        f"env {launcher_env}",
    )
    non_publisher_launcher = launcher.replace(launcher_publisher, "", 1)
    for write_name in ATTIC_WRITE_NAMES:
        require(
            write_name not in non_publisher_launcher,
            f"{LAUNCHER_WORKFLOW}: {write_name} escaped the "
            f"{LAUNCHER_PUBLISHER_STEP!r} step of {LAUNCHER_PUBLISHER_JOB}",
        )
        # Independent of the `escaped` check above: that one would still pass
        # if the credential appeared twice INSIDE the publisher step. Count the
        # whole ASSIGNMENT, as the nix-ci checks above do, and not the bare
        # name: `ATTIC_TOKEN: ${{ secrets.ATTIC_TOKEN }}` contains the name
        # twice, so a substring count of a correct file reads 2 and this
        # check would fail on the state it is meant to accept.
        assignment = f"{write_name}: {PUBLISH_ENV[write_name]}"
        require(
            launcher.count(assignment) == 1,
            f"{LAUNCHER_WORKFLOW}: {assignment!r} must reach exactly one step, "
            f"found {launcher.count(assignment)}",
        )

    # Fail closed on an approved writer that has no confinement block. The two
    # names are listed literally rather than derived from the dict, so adding
    # a third entry turns this contract RED until its confinement is written
    # -- the dict alone cannot grant write access.
    require(
        set(APPROVED_ATTIC_WRITERS) == {"nix-ci.yml", LAUNCHER_WORKFLOW},
        f"an APPROVED_ATTIC_WRITERS entry has no confinement block in "
        f"{CONTRACT_FILE}: the set is "
        f"{sorted(APPROVED_ATTIC_WRITERS)}, the confined writers are "
        f"['cloud-launcher-release.yml', 'nix-ci.yml']. Write the block, "
        f"citing the dated human approval, before adding the name.",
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
        'if [[ -z "${ATTIC_TOKEN:-}" && "$no_push" == "false" ]]': 2,
        'error "ATTIC_TOKEN environment variable is required for Attic pushes"': 2,
        "printf '::add-mask::%s\\n' \"$ATTIC_TOKEN\"": 1,
        "nix shell --accept-flake-config nixpkgs#attic-client -c attic": 1,
        'login --set-default ci "$attic_endpoint" "$ATTIC_TOKEN"': 1,
        "push --jobs 1 --ignore-upstream-cache-filter": 1,
        '"$attic_cache" "${out_path_array[@]}"': 1,
        NARINFO_CURL_ARGS_BLOCK: 1,
        AUTHENTICATED_NARINFO_BLOCK: 1,
        '[[ "$no_push" == "false" ]] && bearer_token="$ATTIC_TOKEN"': 1,
        'validate_attic_token "$ATTIC_TOKEN" || return': 1,
        'validate_cache_url "$cache_url" || return': 2,
        ATTIC_LOGIN_BLOCK: 1,
        ATTIC_PUSH_BLOCK: 1,
        ATOMIC_PUBLICATION_BLOCK: 1,
        "if [[ \"$token\" == *$'\\r'* || \"$token\" == *$'\\n'* ]]": 1,
        'file_size = "N/A"': 1,
        "if (invalid || store_count != 1 || nar_count != 1 || file_count > 1)": 1,
        'error "Malformed narinfo: require matching StorePath, one numeric NarSize, and at most one numeric FileSize"': 1,
        '$0 != "StorePath: " expected_store_path': 1,
        "/^NarSize: [0-9]+$/": 1,
        "/^[[:space:]]*FileSize([^[:alnum:]_]|$)/": 1,
        "/^FileSize: [0-9]+$/": 1,
        "/[[:cntrl:]]/": 1,
        "IFS=$'\\t' read -r nar_size file_size <<<\"$size_fields\"": 1,
        "IFS=$'\\t' read -r nar_bytes file_bytes <<<\"$size_fields\"": 1,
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
        helper_text.count("$ATTIC_TOKEN") == 4,
        "ATTIC_TOKEN may only be validated, masked, passed to login, and copied for the authenticated read",
    )
    # Only the exact bounded upload block may wait. Narinfo must still use a
    # single bounded read, never an indexing delay, HTTP retry or redirect.
    outside_upload = helper_text.replace(ATTIC_PUSH_BLOCK, "", 1)
    require(
        "sleep " not in outside_upload
        and "--wait" not in helper_text
        and "--retry" not in helper_text
        and "--location" not in helper_text,
        "narinfo publication must not use indexing waits, retries, or authenticated redirects",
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


def expect_rejected(
    workflows: dict[str, str], helper_text: str, label: str, reason: str = ""
) -> None:
    """With `reason`, a refusal whose message does not contain it is no proof."""
    try:
        validate(workflows, helper_text)
    except ContractError as error:
        if reason not in str(error):
            raise AssertionError(f"{label} was refused for another reason: {error}")
        return
    raise AssertionError(f"hostile mutation was accepted: {label}")


def source_mutation_tests(workflows: dict[str, str], helper_text: str) -> int:
    mutations = 0

    for name, expected_count in EXPECTED_CALLERS.items():
        start = 0
        for call_number in range(1, expected_count + 1):
            index = workflows[name].find(SETUP_ACTION, start)
            require(
                index >= 0,
                f"test fixture could not find {name} setup call {call_number}",
            )
            mutated = copy.deepcopy(workflows)
            mutated[name] = (
                workflows[name][:index]
                + "uses: actions/setup-node@v4"
                + workflows[name][index + len(SETUP_ACTION) :]
            )
            expect_rejected(
                mutated, helper_text, f"remove {name} setup call {call_number}"
            )
            mutations += 1
            start = index + len(SETUP_ACTION)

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

    mutated = {
        name: text.replace(SETUP_ACTION, "uses: actions/setup-node@v4")
        for name, text in workflows.items()
    }
    expect_rejected(mutated, helper_text, "remove every setup-nix call")
    mutations += 1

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
        "Build and push package to Attic",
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
        "      - name: Generate PR comment",
        "      - name: Leak writer credential\n"
        "        env:\n"
        "          ATTIC_TOKEN: ${{ secrets.ATTIC_TOKEN }}\n"
        "        run: true\n\n"
        "      - name: Generate PR comment",
        1,
    )
    expect_rejected(mutated, helper_text, "leak writer token outside publisher steps")
    mutations += 1

    # The SECOND approved writer's controls. Without these the confinement
    # block added for cloud-launcher-release.yml would be an unkilled check:
    # the contract would be green both with it and with it deleted.
    for key, value in NIX_CI_PUBLISH_ENV.items():
        mutated = copy.deepcopy(workflows)
        original = mutated[LAUNCHER_WORKFLOW]
        job = job_block(original, LAUNCHER_PUBLISHER_JOB, LAUNCHER_WORKFLOW)
        publisher = step_block(job, LAUNCHER_PUBLISHER_STEP, LAUNCHER_WORKFLOW)
        needle = f"          {key}: {value}"
        require(
            needle in publisher,
            f"test fixture could not find launcher publisher field {key}",
        )
        mutated[LAUNCHER_WORKFLOW] = original.replace(
            publisher, publisher.replace(needle, "", 1), 1
        )
        expect_rejected(
            mutated, helper_text, f"remove launcher publisher {key}"
        )
        mutations += 1

    # A write credential in a SECOND step of the approved job: the approval is
    # of one step, and this is the shape the `escaped` and exactly-one-step
    # checks exist to catch. Anchored on the step that follows the publisher.
    mutated = copy.deepcopy(workflows)
    leak_anchor = """      # Only the checksums leave the cache: the image files"""
    original = mutated[LAUNCHER_WORKFLOW]
    require(
        original.count(leak_anchor) == 1,
        "mutation fixture missed the launcher leak anchor",
    )
    mutated[LAUNCHER_WORKFLOW] = original.replace(
        leak_anchor,
        "      - name: Leak writer credential\n"
        "        env:\n"
        "          ATTIC_TOKEN: ${{ secrets.ATTIC_TOKEN }}\n"
        "        run: true\n\n" + leak_anchor,
        1,
    )
    expect_rejected(
        mutated,
        helper_text,
        "leak writer token outside the launcher publisher step",
    )
    mutations += 1

    # The approval is anchored to a NAMED step of a NAMED job. Renaming either
    # must fail rather than silently stop checking: a check addressed by a name
    # that no longer exists is the quietest way to lose a property.
    for find, replace, label in (
        (
            f"      - name: {LAUNCHER_PUBLISHER_STEP}",
            "      - name: Build the images",
            "rename the launcher publisher step",
        ),
        (
            f"  {LAUNCHER_PUBLISHER_JOB}:",
            "  hub-images:",
            "rename the launcher publisher job",
        ),
    ):
        mutated = copy.deepcopy(workflows)
        original = mutated[LAUNCHER_WORKFLOW]
        require(original.count(find) == 1, f"mutation fixture missed {label}")
        mutated[LAUNCHER_WORKFLOW] = original.replace(find, replace, 1)
        expect_rejected(mutated, helper_text, label)
        mutations += 1

    # The approved set is CLOSED: a third workflow that names a write
    # credential is refused however plausible the step looks. This is the
    # control for APPROVED_ATTIC_WRITERS itself -- the property that makes it
    # a reviewed set rather than a hole.
    unapproved = next(
        name for name in sorted(workflows) if name not in APPROVED_ATTIC_WRITERS
    )
    mutated = copy.deepcopy(workflows)
    mutated[unapproved] = (
        mutated[unapproved]
        + "\n# - name: Push to attic\n"
        + "#   env:\n"
        + "#     ATTIC_TOKEN: ${{ secrets.ATTIC_TOKEN }}\n"
    )
    expect_rejected(
        mutated, helper_text, f"name a write credential in {unapproved}"
    )
    mutations += 1

    for needle, replacement, label in (
        (
            'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor"',
            'MAIN_PKG=".#packages.${{ matrix.system }}.agent-harbor-cli"',
            "restore unexported Linux installer output",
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

    expect_rejected(
        workflows,
        helper_text.replace(
            '      validate_attic_token "$ATTIC_TOKEN" || return\n', "", 1
        ),
        "remove bearer-token control-character validation",
    )
    mutations += 1

    for needle, replacement, label in (
        (
            ATTIC_LOGIN_BLOCK,
            '    "${attic[@]}" login --set-default ci "$attic_endpoint" "$ATTIC_TOKEN"\n',
            "mask an Attic login failure in metadata",
        ),
        (
            ATTIC_PUSH_BLOCK,
            '    "${attic[@]}" push --jobs 1 --ignore-upstream-cache-filter \\\n'
            '      "$attic_cache" "${out_path_array[@]}"\n',
            "mask an Attic push failure in metadata",
        ),
        (
            ATOMIC_PUBLICATION_BLOCK,
            '    mkdir -p -- "$(dirname "$output_file")"\n'
            '    printf \'%s\\n\' "$json_output" >"$output_file"\n',
            "publish metadata directly without atomic staging",
        ),
        (
            ATOMIC_PUBLICATION_BLOCK,
            ATOMIC_PUBLICATION_BLOCK.replace(
                '      rm -f -- "$staged_output" || true\n', "", 1
            ),
            "leave staged metadata after a write failure",
        ),
        (
            ATOMIC_PUBLICATION_BLOCK,
            ATOMIC_PUBLICATION_BLOCK.replace(
                '    if mv -- "$staged_output" "$output_file"; then\n',
                '    mv -- "$staged_output" "$output_file"\n'
                '    if printf \'%s\\n\' "$json_output" >"$output_file"; then\n',
                1,
            ),
            "publish metadata before completing its write",
        ),
        (
            '  validate_cache_url "$cache_url" || return\n',
            "",
            "allow cache URL credentials into diagnostics and metadata",
        ),
    ):
        require(needle in helper_text, f"mutation fixture missed {label}")
        expect_rejected(workflows, helper_text.replace(needle, replacement, 1), label)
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
        (
            NARINFO_CURL_ARGS_BLOCK,
            NARINFO_CURL_ARGS_BLOCK.replace("  --fail\n", ""),
            "remove strict narinfo HTTP failure handling",
        ),
        (
            NARINFO_CURL_ARGS_BLOCK,
            NARINFO_CURL_ARGS_BLOCK.replace("  --connect-timeout 10\n", ""),
            "remove narinfo connect timeout",
        ),
        (
            NARINFO_CURL_ARGS_BLOCK,
            NARINFO_CURL_ARGS_BLOCK.replace("  --max-time 30\n", ""),
            "remove narinfo overall timeout",
        ),
        (
            NARINFO_CURL_ARGS_BLOCK,
            NARINFO_CURL_ARGS_BLOCK.replace("  --show-error\n", "  --show-error\n  --retry 3\n"),
            "retry a narinfo read",
        ),
        (
            AUTHENTICATED_NARINFO_BLOCK,
            '    sleep 5\n' + AUTHENTICATED_NARINFO_BLOCK,
            "wait for narinfo indexing outside the upload block",
        ),
        (
            NARINFO_CURL_ARGS_BLOCK,
            NARINFO_CURL_ARGS_BLOCK.replace(
                "  --show-error\n", "  --show-error\n  --location\n"
            ),
            "follow an authenticated narinfo redirect",
        ),
        (
            AUTHENTICATED_NARINFO_BLOCK,
            AUTHENTICATED_NARINFO_BLOCK.replace(" --header @-", ""),
            "remove private narinfo authorization header",
        ),
        (
            "if (invalid || store_count != 1 || nar_count != 1 || file_count > 1)",
            "if (invalid || store_count < 1 || nar_count < 1 || file_count > 1)",
            "accept duplicate required narinfo fields",
        ),
        (
            "if (invalid || store_count != 1 || nar_count != 1 || file_count > 1)",
            "if (invalid || store_count != 1 || nar_count != 1 || file_count != 1)",
            "restore mandatory FileSize",
        ),
        (
            "if (invalid || store_count != 1 || nar_count != 1 || file_count > 1)",
            "if (invalid || store_count != 1 || nar_count != 1 || file_count < 0)",
            "accept duplicate optional FileSize",
        ),
        (
            '        file_size = "N/A"\n',
            "",
            "remove absent FileSize sentinel",
        ),
        (
            "/^NarSize: [0-9]+$/",
            "/^NarSize: [^[:space:]]+$/",
            "accept nonnumeric NarSize",
        ),
        (
            "/^FileSize: [0-9]+$/",
            "/^FileSize: [^[:space:]]+$/",
            "accept nonnumeric FileSize",
        ),
        (
            "/^[[:space:]]*FileSize([^[:alnum:]_]|$)/",
            "/^FileSize:/",
            "ignore shadow FileSize fields",
        ),
        (
            '$0 != "StorePath: " expected_store_path',
            "0",
            "accept narinfo for the wrong store path",
        ),
        (
            "/[[:cntrl:]]/",
            "/__never_a_control_character__/",
            "accept control characters in narinfo",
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

    # The dev shell's build inputs and the darwin release closure must stay
    # published (issue 2026-11-21-the-release-macos-job-rebuilds-...).
    nix_ci = workflows["nix-ci.yml"]
    input_line = DEVSHELL_PUBLISHER_LINES[1]
    require(input_line in nix_ci, "mutation fixture missed the inputDerivation push")
    linux_only = (
        '          if [[ "${{ matrix.system }}" == "x86_64-linux" ]]; then\n'
        f"  {input_line}\n"
        "          fi"
    )
    for replacement, label in (
        ("", "push only the dev shell output, not its build inputs"),
        (linux_only, "push the dev shell's build inputs for Linux only"),
    ):
        mutated = copy.deepcopy(workflows)
        mutated["nix-ci.yml"] = nix_ci.replace(input_line, replacement, 1)
        expect_rejected(mutated, helper_text, label)
        mutations += 1

    guard = DARWIN_RELEASE_CLOSURE_GUARD
    for attribute in darwin_release_attributes():
        line = (
            f"            ./scripts/nix-pkg-build.sh build "
            f'".#packages.aarch64-darwin.{attribute}"'
        )
        require(line in nix_ci, f"mutation fixture missed the {attribute} push")
        mutated = copy.deepcopy(workflows)
        mutated["nix-ci.yml"] = nix_ci.replace(line + "\n", "", 1)
        expect_rejected(mutated, helper_text, f"stop publishing darwin {attribute}")
        mutations += 1
        # The same command outside the guard would also run on Linux, where the
        # Linux runner cannot build an aarch64-darwin output.
        mutated = copy.deepcopy(workflows)
        mutated["nix-ci.yml"] = nix_ci.replace(line + "\n", "", 1).replace(
            guard, f"{line[2:]}\n{guard}", 1
        )
        expect_rejected(mutated, helper_text, f"publish darwin {attribute} unguarded")
        mutations += 1

    # The one condition of the package job: changed, missing or extended, it is
    # refused, and for this reason.
    require(
        nix_ci.count(PACKAGE_JOB_HEADER) == 1, "mutation fixture missed build-package"
    )
    head, tail = "  build-package:\n", "    strategy:\n"
    for label, condition in (
        ("publish the release closure only on push", "    if: github.event_name == 'push'\n"),
        (
            "admit pull requests by the owner of their repository",
            "    if: github.event_name != 'pull_request' || github.event.pull_request"
            ".head.repo.owner.login == github.repository_owner\n",
        ),
        ("remove the package job's condition", ""),
        ("let every pull request in", f"    if: {SAME_REPOSITORY} || true\n"),
        (
            "narrow the package job's condition",
            f"    if: ({SAME_REPOSITORY}) && (github.run_attempt == '1')\n",
        ),
        (
            "continue the package job's condition on the next line",
            f"    if: {SAME_REPOSITORY}\n      || true\n",
        ),
        (
            "give the package job a second, quoted condition",
            f'    if: {SAME_REPOSITORY}\n    "if": always()\n',
        ),
    ):
        mutated = copy.deepcopy(workflows)
        mutated["nix-ci.yml"] = nix_ci.replace(
            PACKAGE_JOB_HEADER, head + condition + tail, 1
        )
        expect_rejected(mutated, helper_text, label, PACKAGE_JOB_CONDITION_REFUSAL)
        mutations += 1
    return mutations


def write_executable(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


def write_fake_sleep(fake_bin: Path) -> None:
    write_executable(
        fake_bin / "sleep",
        """#!/usr/bin/env bash
set -euo pipefail
# Successfully record finite numeric delays; the Python trace oracle, not this
# external boundary, enforces the allowed 5/10 sequence and absence of extras.
printf 'sleep:%s\\n' "$*" >> "$TEST_EVENT_LOG"
[[ "$#" -eq 1 && "$1" =~ ^[0-9]+([.][0-9]+)?$ ]]
""",
    )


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
            "TEST_CURL_ARGV_LOG": str(nix_log.with_name("curl-argv.log")),
            "TEST_CURL_STDIN_LOG": str(nix_log.with_name("curl-stdin.log")),
            "TEST_EVENT_LOG": str(nix_log.with_name("events.log")),
            "TEST_PROCESS_VIOLATION_LOG": str(
                nix_log.with_name("process-violations.log")
            ),
            "TMPDIR": str(nix_log.parent),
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
        "TEST_CURL_MODE",
        "TEST_NARINFO_BODY",
        "TEST_REQUIRE_AUTH",
        "TEST_ATTIC_LOGIN_EXIT",
        "TEST_ATTIC_PUSH_EXIT",
        "TEST_ATTIC_PUSH_SEQUENCE",
        "TEST_METADATA_OUTPUT",
        "TEST_MKDIR_EXIT",
        "TEST_MKTEMP_EXIT",
        "TEST_MKTEMP_MODE",
        "TEST_MV_EXIT",
    ):
        env.pop(name, None)
    if env_updates:
        env.update(env_updates)
    log_dir = Path(os.environ.get("AH_TEST_LOG_DIR", ROOT / ".result/test-logs"))
    log_dir.mkdir(parents=True, exist_ok=True)
    # Every real helper invocation retains its output and ordered boundary
    # trace, including mutant failures. Only synthetic credentials are used.
    with tempfile.NamedTemporaryFile(
        mode="w",
        encoding="utf-8",
        prefix="attic-helper-",
        suffix=".log",
        dir=log_dir,
        delete=False,
    ) as log:
        try:
            result = subprocess.run(
                [str(helper_path), *arguments],
                cwd=ROOT,
                env=env,
                text=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=False,
            )
            log.write(
                f"helper={helper_path}; arguments={arguments!r}; exit={result.returncode}\n"
            )
            log.write(f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}\n")
            events = Path(env["TEST_EVENT_LOG"])
            if events.exists():
                log.write(f"events:\n{events.read_text(encoding='utf-8')}\n")
            return result
        except Exception as error:
            log.write(f"helper invocation failed: {type(error).__name__}: {error}\n")
            raise
        finally:
            log.flush()
            print(f"helper log: {log.name} ({Path(log.name).stat().st_size} bytes)")


def executable_helper_tests(
    *, retry_helper_path: Path = HELPER_PATH, retry_only: bool = False
) -> int:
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
token_count=0
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == *"$ATTIC_TOKEN"* ]]; then
    token_count=$((token_count + 1))
  fi
done
if [[ "$token_count" -gt 0 ]] &&
  ! { [[ "$token_count" -eq 1 && "$#" -eq 10 ]] &&
    [[ "$1" == shell && "$2" == --accept-flake-config && "$4" == -c ]] &&
    [[ "$5" == attic && "$6" == login && "$7" == --set-default ]] &&
    [[ "$8" == ci && "${10}" == "$ATTIC_TOKEN" ]]; }; then
  printf 'nix-token-placement\\n' >> "$TEST_PROCESS_VIOLATION_LOG"
  exit 99
fi
redacted_args=()
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == "$ATTIC_TOKEN" ]]; then
    arg='<redacted>'
  fi
  redacted_args+=("$arg")
done
printf '%s\\n' "${redacted_args[*]}" >> "$TEST_NIX_LOG"
printf 'nix:%s\\n' "${redacted_args[*]}" >> "$TEST_EVENT_LOG"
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
token_count=0
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == *"$ATTIC_TOKEN"* ]]; then
    token_count=$((token_count + 1))
  fi
done
if [[ "$token_count" -gt 0 ]] &&
  ! { [[ "$token_count" -eq 1 && "$#" -eq 5 ]] &&
    [[ "$1" == login && "$2" == --set-default && "$3" == ci ]] &&
    [[ "$5" == "$ATTIC_TOKEN" ]]; }; then
  printf 'attic-token-placement\\n' >> "$TEST_PROCESS_VIOLATION_LOG"
  exit 99
fi
redacted_args=()
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == "$ATTIC_TOKEN" ]]; then
    arg='<redacted>'
  fi
  redacted_args+=("$arg")
done
printf '%s\\n' "${redacted_args[*]}" >> "$TEST_ATTIC_LOG"
printf 'attic:%s\\n' "${redacted_args[*]}" >> "$TEST_EVENT_LOG"
if [[ "${1:-}" == login && -n "${TEST_ATTIC_LOGIN_EXIT:-}" ]]; then
  exit "$TEST_ATTIC_LOGIN_EXIT"
fi
if [[ "${1:-}" == push && -n "${TEST_ATTIC_PUSH_EXIT:-}" ]]; then
  exit "$TEST_ATTIC_PUSH_EXIT"
fi
if [[ "${1:-}" == push && -n "${TEST_ATTIC_PUSH_SEQUENCE:-}" ]]; then
  # Count actual child-process calls, never derive attempts from helper state.
  push_count=$(grep -c '^push ' "$TEST_ATTIC_LOG")
  read -ra statuses <<< "$TEST_ATTIC_PUSH_SEQUENCE"
  if ((push_count > ${#statuses[@]})); then
    exit 98
  fi
  exit "${statuses[$((push_count - 1))]}"
fi
""",
        )
        write_fake_sleep(fake_bin)
        write_executable(
            fake_bin / "curl",
            """#!/usr/bin/env bash
set -euo pipefail
args=("$@")
header_stdin=''
has_fail=false
output_path=''
logged_args=("${args[@]}")
for ((index = 0; index < ${#args[@]}; index++)); do
  [[ "${args[$index]}" == '--fail' ]] && has_fail=true
  if [[ "${args[$index]}" == '--output' ]]; then
    output_path="${args[$((index + 1))]:-}"
    logged_args[$((index + 1))]='<narinfo-response>'
  fi
  if [[ "${args[$index]}" == '--header' && "${args[$((index + 1))]:-}" == '@-' ]]; then
    header_stdin=$(cat)
  fi
done
printf '%s\\0' "${args[@]}" >> "$TEST_CURL_ARGV_LOG"
printf '%s\\n' "${logged_args[*]}" >> "$TEST_CURL_LOG"
printf '%s' "$header_stdin" > "$TEST_CURL_STDIN_LOG"
printf 'curl:%s\\n' "${logged_args[*]}" >> "$TEST_EVENT_LOG"
if [[ -n "${ATTIC_TOKEN:-}" ]]; then
  for arg in "${args[@]}"; do
    if [[ "$arg" == *"$ATTIC_TOKEN"* ]]; then
      printf 'curl-token-placement\\n' >> "$TEST_PROCESS_VIOLATION_LOG"
    fi
  done
fi

emit_body() {
  if [[ -n "$output_path" ]]; then
    printf '%s\\n' "$1" > "$output_path"
  else
    printf '%s\\n' "$1"
  fi
}

mode="${TEST_CURL_MODE:-success}"
if [[ -n "${TEST_REQUIRE_AUTH:-}" && "$header_stdin" != "Authorization: Bearer ${ATTIC_TOKEN:-}" ]]; then
  mode='http-401'
fi

case "$mode" in
  success)
    body="${TEST_NARINFO_BODY:-}"
    if [[ -z "$body" ]]; then
      body='StorePath: /nix/store/aaaaaaaa-first
NarSize: 1048576
FileSize: 524288'
    fi
    emit_body "$body"
    ;;
  http-401)
    body="${TEST_NARINFO_BODY:-}"
    if [[ -z "$body" ]]; then
      body='{\"code\":401,\"error\":\"Unauthorized\",\"message\":\"Unauthorized.\"}'
    fi
    emit_body "$body"
    if [[ "$has_fail" == true ]]; then
      printf 'curl: (22) The requested URL returned error: 401\\n' >&2
      exit 22
    fi
    ;;
  transport)
    printf 'curl: (7) Failed to connect to cache endpoint\\n' >&2
    exit 7
    ;;
  nul)
    if [[ -n "$output_path" ]]; then
      printf 'StorePath: /nix/store/aaaaaaaa-first\\nNarSize: 1048576\\0hidden\\nFileSize: 524288\\n' > "$output_path"
    else
      printf 'StorePath: /nix/store/aaaaaaaa-first\\nNarSize: 1048576\\0hidden\\nFileSize: 524288\\n'
    fi
    ;;
  nul-file)
    if [[ -n "$output_path" ]]; then
      printf 'StorePath: /nix/store/aaaaaaaa-first\\nNarSize: 1048576\\nFileSize: 524288\\0hidden\\n' > "$output_path"
    else
      printf 'StorePath: /nix/store/aaaaaaaa-first\\nNarSize: 1048576\\nFileSize: 524288\\0hidden\\n'
    fi
    ;;
  *)
    printf 'unsupported fake curl mode: %s\\n' "$mode" >&2
    exit 98
    ;;
esac
""",
        )
        require(
            REAL_MKDIR is not None and REAL_MKTEMP is not None and REAL_MV is not None,
            "test host is missing mkdir, mktemp, or mv",
        )
        write_executable(
            fake_bin / "mkdir",
            f"""#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${{TEST_MKDIR_EXIT:-}}" ]]; then
  exit "${{TEST_MKDIR_EXIT}}"
fi
exec "{REAL_MKDIR}" "$@"
""",
        )
        write_executable(
            fake_bin / "mktemp",
            f"""#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${{TEST_METADATA_OUTPUT:-}}" &&
  "${{1:-}}" == "${{TEST_METADATA_OUTPUT}}.tmp.XXXXXX" &&
  -n "${{TEST_MKTEMP_EXIT:-}}" ]]; then
  exit "${{TEST_MKTEMP_EXIT}}"
fi
if [[ -n "${{TEST_METADATA_OUTPUT:-}}" &&
  "${{1:-}}" == "${{TEST_METADATA_OUTPUT}}.tmp.XXXXXX" &&
  "${{TEST_MKTEMP_MODE:-}}" == write-fail ]]; then
  staged_path="${{1%XXXXXX}}write-fail"
  ln -s /dev/full "$staged_path"
  printf '%s\\n' "$staged_path"
  exit 0
fi
exec "{REAL_MKTEMP}" "$@"
""",
        )
        write_executable(
            fake_bin / "mv",
            f"""#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${{TEST_MV_EXIT:-}}" ]]; then
  exit "${{TEST_MV_EXIT}}"
fi
exec "{REAL_MV}" "$@"
""",
        )

        attic_log = temp / "attic.log"
        curl_log = temp / "curl.log"
        curl_argv_log = temp / "curl-argv.log"
        curl_stdin_log = temp / "curl-stdin.log"
        event_log = temp / "events.log"
        process_violation_log = temp / "process-violations.log"
        publisher_env = {
            "ATTIC_TOKEN": "contract-secret",
            "ATTIC_CACHE": "agent-harbor",
            "ATTIC_ENDPOINT": "https://attic.example/",
            "ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor",
            "GITHUB_ACTIONS": "true",
            "TEST_ATTIC_LOG": str(attic_log),
            "TEST_CURL_LOG": str(curl_log),
            "TEST_CURL_ARGV_LOG": str(curl_argv_log),
            "TEST_CURL_STDIN_LOG": str(curl_stdin_log),
            "TEST_EVENT_LOG": str(event_log),
            "TEST_PROCESS_VIOLATION_LOG": str(process_violation_log),
            "TEST_REQUIRE_AUTH": "1",
        }

        def reset_fake_logs() -> None:
            for log_path in (
                nix_log,
                attic_log,
                curl_log,
                curl_argv_log,
                curl_stdin_log,
                event_log,
                process_violation_log,
            ):
                log_path.write_text("", encoding="utf-8")

        def captured_curl_argv() -> list[str]:
            raw = curl_argv_log.read_bytes()
            require(raw.endswith(b"\0"), "fake curl did not capture NUL-delimited argv")
            return [part.decode("utf-8") for part in raw[:-1].split(b"\0")]

        def require_exact_curl_argv(*, authenticated: bool) -> None:
            argv = captured_curl_argv()
            expected_tail = (
                ["--header", "@-", NARINFO_URL] if authenticated else [NARINFO_URL]
            )
            require(
                argv[: len(CURL_BASE_ARGV)] == list(CURL_BASE_ARGV)
                and argv[len(CURL_BASE_ARGV)] == "--output"
                and Path(argv[len(CURL_BASE_ARGV) + 1]).parent == temp
                and Path(argv[len(CURL_BASE_ARGV) + 1]).name.startswith(
                    "agent-harbor-narinfo."
                )
                and argv[len(CURL_BASE_ARGV) + 2 :] == expected_tail,
                "curl did not receive the exact bounded narinfo arguments",
            )
            require(
                all("contract-secret" not in arg for arg in argv),
                "ATTIC_TOKEN appeared in curl argv",
            )

        def require_mask_only_output(
            result: subprocess.CompletedProcess[str], context: str
        ) -> None:
            require(
                result.stdout.splitlines() == ["::add-mask::contract-secret"]
                and "contract-secret" not in result.stderr,
                f"{context} exposed publisher output beyond the mandatory add-mask command",
            )

        # Use the same behavioral oracle for the actual helper and executable
        # mutants. Fake only external Nix/Attic/curl/sleep boundaries, not the
        # helper's retry decisions. Different failures expose first/last-status
        # confusion; success on each attempt proves the finite retry budget.
        for command in ("build", "metadata"):
            scenarios = [
                (statuses, "success")
                for statuses in ((0,), (71, 0), (71, 72, 0), (71, 72, 73))
            ]
            if command == "metadata":
                scenarios += [((71, 72, 0), "http-401"), ((71, 72, 0), "transport")]
            for statuses, read_mode in scenarios:
                context = f"upload retry {command} {statuses} {read_mode}"
                reset_fake_logs()
                output_path = temp / "retry-metadata.json"
                output_path.write_text("previous-metadata\n", encoding="utf-8")
                args = [command]
                if command == "metadata":
                    args += ["--output", str(output_path)]
                args += [".#packages.x86_64-linux.ah-agents"]
                result = run_helper(
                    fake_bin, nix_log, *args,
                    env_updates={
                        **publisher_env,
                        "TEST_ATTIC_PUSH_SEQUENCE": " ".join(map(str, statuses)),
                        "TEST_CURL_MODE": read_mode,
                        **({"TEST_NIX_SINGLE_OUTPUT": "1"} if command == "metadata" else {}),
                    },
                    helper_path=retry_helper_path,
                )
                require(
                    result.returncode == (
                        {"http-401": 22, "transport": 7}.get(read_mode, statuses[-1])
                    ),
                    f"{context}: wrong terminal status {result.returncode}",
                )
                paths = "/nix/store/aaaaaaaa-first"
                if command == "build":
                    paths += " /nix/store/bbbbbbbb-second"
                push_args = (
                    "push --jobs 1 --ignore-upstream-cache-filter agent-harbor " + paths
                )
                expected_events = [
                    "nix:build -L .#packages.x86_64-linux.ah-agents --no-link --print-out-paths",
                    "nix:shell --accept-flake-config nixpkgs#attic-client -c attic login --set-default ci https://attic.example/ <redacted>",
                    "attic:login --set-default ci https://attic.example/ <redacted>",
                ]
                for attempt in range(len(statuses)):
                    expected_events += [
                        "nix:shell --accept-flake-config nixpkgs#attic-client -c attic " + push_args,
                        "attic:" + push_args,
                    ]
                    if attempt + 1 < len(statuses):
                        expected_events += [f"sleep:{5 * (2 ** attempt)}"]
                if statuses[-1] == 0 and command == "metadata":
                    expected_events += [f"curl:{CURL_AUTH_ARGS}"]
                    if read_mode == "success":
                        expected_events += [
                            "nix:path-info -rSh /nix/store/aaaaaaaa-first",
                            "nix:path-info -r /nix/store/aaaaaaaa-first",
                        ]
                    require_exact_curl_argv(authenticated=True)
                if statuses[-1] == 0 and command == "metadata" and read_mode == "success":
                    require(
                        curl_stdin_log.read_text(encoding="utf-8") == BEARER_STDIN,
                        f"{context}: authenticated read lost its confined header",
                    )
                    require(
                        json.loads(output_path.read_text(encoding="utf-8")) == {
                            "system": "x86_64-linux",
                            "store_path": "/nix/store/aaaaaaaa-first",
                            "narinfo_url": NARINFO_URL,
                            "nar_size": "1.0MiB",
                            "file_size": "512.0KiB",
                            "closure_size": "196.7 MiB",
                            "closure_count": "2",
                        },
                        f"{context}: wrong published metadata",
                    )
                else:
                    require(
                        (read_mode != "success" or curl_log.read_text(encoding="utf-8") == "")
                        and output_path.read_text(encoding="utf-8") == "previous-metadata\n",
                        f"{context}: unexpected narinfo read or metadata mutation",
                    )
                events = event_log.read_text(encoding="utf-8")
                require(
                    events.splitlines() == expected_events,
                    f"{context}: wrong build/login/push/backoff/read order: {events!r}",
                )
                expected_stdout = ["::add-mask::contract-secret"]
                if command == "build" and statuses[-1] == 0:
                    expected_stdout += paths.split()
                require(
                    result.stdout.splitlines() == expected_stdout
                    and "contract-secret" not in result.stderr + events
                    and process_violation_log.read_text(encoding="utf-8") == "",
                    f"{context}: output paths or token confinement violated",
                )
                require(
                    result.stderr.count("retrying in ") == len(statuses) - 1,
                    f"{context}: unexpected retry diagnostics",
                )
                cases += 1

        if retry_only:
            return cases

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
                "shell --accept-flake-config nixpkgs#attic-client -c attic login --set-default ci https://attic.example/ <redacted>",
                "shell --accept-flake-config nixpkgs#attic-client -c attic push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second",
            ],
            f"build helper executed unexpected commands: {log_lines}",
        )
        attic_lines = attic_log.read_text(encoding="utf-8").splitlines()
        require(
            attic_lines
            == [
                "login --set-default ci https://attic.example/ <redacted>",
                "push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first /nix/store/bbbbbbbb-second",
            ],
            f"build helper executed unexpected Attic commands: {attic_lines}",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.agent-harbor --no-link --print-out-paths",
                "nix:shell --accept-flake-config nixpkgs#attic-client -c attic login --set-default ci https://attic.example/ <redacted>",
                "attic:login --set-default ci https://attic.example/ <redacted>",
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
        require_mask_only_output(result, "successful Actions metadata")
        require(
            curl_log.read_text(encoding="utf-8").splitlines() == [CURL_AUTH_ARGS],
            "metadata queried the wrong narinfo URL or curl flags",
        )
        require(
            curl_stdin_log.read_text(encoding="utf-8") == BEARER_STDIN,
            "publisher metadata did not send the exact Bearer header through stdin",
        )
        require_exact_curl_argv(authenticated=True)
        retained_without_header = "\n".join(
            (
                nix_log.read_text(encoding="utf-8"),
                attic_log.read_text(encoding="utf-8"),
                curl_log.read_text(encoding="utf-8"),
                curl_argv_log.read_bytes().decode("utf-8").replace("\0", "\n"),
                event_log.read_text(encoding="utf-8"),
                process_violation_log.read_text(encoding="utf-8"),
                metadata,
                result.stderr,
            )
        )
        require(
            "contract-secret" not in retained_without_header,
            "publisher token escaped into argv, diagnostics, metadata, or command logs",
        )
        require(
            process_violation_log.read_text(encoding="utf-8") == "",
            "fake process guards detected an unauthorized token placement",
        )
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.ah-agents --no-link --print-out-paths",
                "nix:shell --accept-flake-config nixpkgs#attic-client -c attic login --set-default ci https://attic.example/ <redacted>",
                "attic:login --set-default ci https://attic.example/ <redacted>",
                "nix:shell --accept-flake-config nixpkgs#attic-client -c attic push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first",
                "attic:push --jobs 1 --ignore-upstream-cache-filter agent-harbor /nix/store/aaaaaaaa-first",
                f"curl:{CURL_AUTH_ARGS}",
                "nix:path-info -rSh /nix/store/aaaaaaaa-first",
                "nix:path-info -r /nix/store/aaaaaaaa-first",
            ],
            "metadata must collect narinfo and closure stats only after the synchronous push",
        )
        cases += 1

        metadata_without_file_size_path = temp / "metadata-without-file-size.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--output",
            str(metadata_without_file_size_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1048576"
                ),
            },
        )
        require(
            result.returncode == 0,
            f"metadata without FileSize failed: {result.stderr}",
        )
        metadata_without_file_size = json.loads(
            metadata_without_file_size_path.read_text(encoding="utf-8")
        )
        require(
            metadata_without_file_size
            == {
                "system": "x86_64-linux",
                "store_path": "/nix/store/aaaaaaaa-first",
                "narinfo_url": NARINFO_URL,
                "nar_size": "1.0MiB",
                "file_size": "N/A",
                "closure_size": "196.7 MiB",
                "closure_count": "2",
            },
            "metadata without FileSize did not publish the exact N/A JSON sentinel",
        )
        require_mask_only_output(result, "metadata without FileSize")
        require_exact_curl_argv(authenticated=True)
        require(
            curl_stdin_log.read_text(encoding="utf-8") == BEARER_STDIN
            and process_violation_log.read_text(encoding="utf-8") == "",
            "metadata without FileSize weakened authenticated narinfo handling",
        )
        cases += 1

        atomic_failures = (
            (
                "mkdir",
                temp / "missing-parent" / "metadata.json",
                {"TEST_MKDIR_EXIT": "72"},
                72,
                "Failed to create metadata directory",
                False,
            ),
            (
                "mktemp",
                temp / "metadata-mktemp-failed.json",
                {"TEST_MKTEMP_EXIT": "73"},
                73,
                "Failed to stage metadata",
                True,
            ),
            (
                "write",
                temp / "metadata-write-failed.json",
                {"TEST_MKTEMP_MODE": "write-fail"},
                1,
                "Failed to write staged metadata",
                True,
            ),
            (
                "mv",
                temp / "metadata-mv-failed.json",
                {"TEST_MV_EXIT": "74"},
                74,
                "Failed to publish metadata",
                True,
            ),
        )
        for (
            failure_name,
            failure_path,
            failure_env,
            expected_exit,
            diagnostic,
            preexisting,
        ) in atomic_failures:
            if preexisting:
                failure_path.write_text("pre-existing-metadata\n", encoding="utf-8")
            reset_fake_logs()
            result = run_helper(
                fake_bin,
                nix_log,
                "metadata",
                "--output",
                str(failure_path),
                ".#packages.x86_64-linux.ah-agents",
                env_updates={
                    **publisher_env,
                    "TEST_NIX_SINGLE_OUTPUT": "1",
                    "TEST_METADATA_OUTPUT": str(failure_path),
                    **failure_env,
                },
            )
            require(
                result.returncode == expected_exit and diagnostic in result.stderr,
                f"metadata {failure_name} failure did not preserve status/diagnostic",
            )
            require(
                (
                    failure_path.read_text(encoding="utf-8")
                    == "pre-existing-metadata\n"
                    if preexisting
                    else not failure_path.exists()
                )
                and not list(failure_path.parent.glob(f"{failure_path.name}.tmp.*")),
                f"metadata {failure_name} failure replaced output or left a partial artifact",
            )
            require(
                "contract-secret" not in result.stderr
                and process_violation_log.read_text(encoding="utf-8") == "",
                f"metadata {failure_name} failure leaked the token",
            )
            require_mask_only_output(result, f"metadata {failure_name} failure")
            cases += 1

        for attic_phase, expected_exit, failure_env in (
            ("login", 75, {"TEST_ATTIC_LOGIN_EXIT": "75"}),
            ("push", 76, {"TEST_ATTIC_PUSH_EXIT": "76"}),
        ):
            failed_publish_path = temp / f"metadata-attic-{attic_phase}-failed.json"
            reset_fake_logs()
            result = run_helper(
                fake_bin,
                nix_log,
                "metadata",
                "--output",
                str(failed_publish_path),
                ".#packages.x86_64-linux.ah-agents",
                env_updates={
                    **publisher_env,
                    "TEST_NIX_SINGLE_OUTPUT": "1",
                    **failure_env,
                },
            )
            require(
                result.returncode == expected_exit
                and f"Attic {attic_phase} failed" in result.stderr,
                f"metadata did not propagate Attic {attic_phase} exit {expected_exit}",
            )
            events = event_log.read_text(encoding="utf-8").splitlines()
            require(
                events[-1].startswith(f"attic:{attic_phase} ")
                and not any(event.startswith("curl:") for event in events)
                and not failed_publish_path.exists(),
                f"metadata continued after failed Attic {attic_phase}",
            )
            require(
                curl_argv_log.read_bytes() == b""
                and process_violation_log.read_text(encoding="utf-8") == ""
                and "contract-secret" not in result.stderr,
                f"failed Attic {attic_phase} leaked a token or queried narinfo",
            )
            require_mask_only_output(result, f"failed Attic {attic_phase}")
            cases += 1

        valid_narinfo = (
            "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1048576\nFileSize: 524288"
        )
        remote_failures = (
            ("http-401", valid_narinfo, 22, "curl exit 22"),
            ("transport", "", 7, "curl exit 7"),
        )
        for failure_name, response_body, expected_exit, diagnostic in remote_failures:
            failed_read_path = temp / f"metadata-{failure_name}.json"
            reset_fake_logs()
            result = run_helper(
                fake_bin,
                nix_log,
                "metadata",
                "--output",
                str(failed_read_path),
                ".#packages.x86_64-linux.ah-agents",
                env_updates={
                    **publisher_env,
                    "TEST_NIX_SINGLE_OUTPUT": "1",
                    "TEST_CURL_MODE": failure_name,
                    "TEST_NARINFO_BODY": response_body,
                },
            )
            require(
                result.returncode == expected_exit,
                f"{failure_name} did not propagate curl exit {expected_exit}: "
                f"{result.returncode}",
            )
            require(
                diagnostic in result.stderr and "contract-secret" not in result.stderr,
                f"{failure_name} did not emit a safe, clear diagnostic: {result.stderr!r}",
            )
            require(
                not failed_read_path.exists()
                and not list(temp.glob(f"{failed_read_path.name}.tmp.*")),
                f"{failure_name} published a final or staged metadata artifact",
            )
            require(
                event_log.read_text(encoding="utf-8").splitlines()[-1]
                == f"curl:{CURL_AUTH_ARGS}",
                f"{failure_name} continued to local stats after the failed read",
            )
            require(
                curl_stdin_log.read_text(encoding="utf-8") == BEARER_STDIN,
                f"{failure_name} did not keep private-cache auth on stdin",
            )
            require_exact_curl_argv(authenticated=True)
            require_mask_only_output(result, failure_name)
            cases += 1

        malformed_narinfos = {
            "json": '{"code":401,"error":"Unauthorized"}',
            "html": "<html><body>Unauthorized</body></html>",
            "missing-store": "NarSize: 1\nFileSize: 2",
            "wrong-store": (
                "StorePath: /nix/store/bbbbbbbb-wrong\nNarSize: 1\nFileSize: 2"
            ),
            "duplicate-store": (
                "StorePath: /nix/store/aaaaaaaa-first\n"
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize: 2"
            ),
            "missing-nar": "StorePath: /nix/store/aaaaaaaa-first\nFileSize: 524288",
            "duplicate-nar": (
                "StorePath: /nix/store/aaaaaaaa-first\n"
                "NarSize: 1\nNarSize: 2\nFileSize: 3"
            ),
            "duplicate-file": (
                "StorePath: /nix/store/aaaaaaaa-first\n"
                "NarSize: 1\nFileSize: 2\nFileSize: 3"
            ),
            "nonnumeric-nar": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: one\nFileSize: 2"
            ),
            "nonnumeric-file": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize: two"
            ),
            "trailing-nar-token": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1 extra\nFileSize: 2"
            ),
            "trailing-file-space": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize: 2 "
            ),
            "leading-file-value": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize:  2"
            ),
            "leading-file-shadow": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\n FileSize: 2"
            ),
            "spaced-colon-file-shadow": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize : 2"
            ),
            "missing-colon-file": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize 2"
            ),
            "equals-file": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize=2"
            ),
            "bare-file": ("StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize"),
            "carriage-return-file": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\nFileSize: 2\r"
            ),
            "tab-separator": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize:\t1\nFileSize: 2"
            ),
            "carriage-return": (
                "StorePath: /nix/store/aaaaaaaa-first\r\nNarSize: 1\nFileSize: 2"
            ),
            "leading-shadow-field": (
                "StorePath: /nix/store/aaaaaaaa-first\n NarSize: 9\n"
                "NarSize: 1\nFileSize: 2"
            ),
            "spaced-colon-shadow-field": (
                "StorePath: /nix/store/aaaaaaaa-first\nNarSize : 9\n"
                "NarSize: 1\nFileSize: 2"
            ),
        }
        for malformed_name, response_body in malformed_narinfos.items():
            malformed_path = temp / f"metadata-malformed-{malformed_name}.json"
            reset_fake_logs()
            result = run_helper(
                fake_bin,
                nix_log,
                "metadata",
                "--output",
                str(malformed_path),
                ".#packages.x86_64-linux.ah-agents",
                env_updates={
                    **publisher_env,
                    "TEST_NIX_SINGLE_OUTPUT": "1",
                    "TEST_NARINFO_BODY": response_body,
                },
            )
            require(
                result.returncode == 65,
                f"{malformed_name} narinfo was not rejected with exit 65: "
                f"{result.returncode}",
            )
            require(
                "require matching StorePath, one numeric NarSize, and at most one numeric FileSize"
                in result.stderr
                and response_body not in result.stderr
                and "contract-secret" not in result.stderr,
                f"{malformed_name} narinfo emitted unsafe/unclear diagnostics",
            )
            require(
                not malformed_path.exists()
                and not list(temp.glob(f"{malformed_path.name}.tmp.*")),
                f"{malformed_name} narinfo published a metadata artifact",
            )
            require(
                event_log.read_text(encoding="utf-8").splitlines()[-1]
                == f"curl:{CURL_AUTH_ARGS}",
                f"{malformed_name} narinfo continued to closure stats",
            )
            require_exact_curl_argv(authenticated=True)
            require_mask_only_output(result, f"malformed {malformed_name} narinfo")
            cases += 1

        nul_path = temp / "metadata-malformed-nul.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--output",
            str(nul_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_CURL_MODE": "nul",
            },
        )
        require(
            result.returncode == 65
            and "Malformed narinfo" in result.stderr
            and "ignored null byte" not in result.stderr
            and not nul_path.exists(),
            "metadata stripped and accepted a NUL-bearing narinfo response",
        )
        require_exact_curl_argv(authenticated=True)
        require_mask_only_output(result, "NUL-bearing narinfo")
        cases += 1

        nul_file_path = temp / "metadata-malformed-nul-file.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--output",
            str(nul_file_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_CURL_MODE": "nul-file",
            },
        )
        require(
            result.returncode == 65
            and "Malformed narinfo" in result.stderr
            and "ignored null byte" not in result.stderr
            and not nul_file_path.exists(),
            "metadata stripped and accepted a NUL-bearing FileSize",
        )
        require_exact_curl_argv(authenticated=True)
        require_mask_only_output(result, "NUL-bearing FileSize")
        cases += 1

        missing_metadata_token_path = temp / "metadata-missing-token.json"
        missing_metadata_token_env = dict(publisher_env)
        missing_metadata_token_env.pop("ATTIC_TOKEN")
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--output",
            str(missing_metadata_token_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates=missing_metadata_token_env,
        )
        require(
            result.returncode != 0
            and "ATTIC_TOKEN environment variable is required" in result.stderr
            and result.stdout == "",
            "publisher metadata accepted a missing token",
        )
        require(
            event_log.read_text(encoding="utf-8") == ""
            and not missing_metadata_token_path.exists(),
            "publisher metadata built or wrote output before rejecting a missing token",
        )
        cases += 1

        injected_token_path = temp / "metadata-injected-token.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--output",
            str(injected_token_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={
                **publisher_env,
                "ATTIC_TOKEN": "contract-secret\r\nX-Injected: true",
            },
        )
        require(
            result.returncode == 64
            and result.stdout == ""
            and "carriage returns or newlines" in result.stderr
            and "X-Injected" not in result.stderr,
            "publisher metadata did not reject a header-injecting token before masking",
        )
        require(
            event_log.read_text(encoding="utf-8") == ""
            and not injected_token_path.exists(),
            "header-injecting token reached a build, cache command, or metadata artifact",
        )
        cases += 1

        embedded_credential_path = temp / "metadata-embedded-url-credential.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--output",
            str(embedded_credential_path),
            ".#packages.x86_64-linux.ah-agents",
            env_updates={
                **publisher_env,
                "ATTIC_SUBSTITUTER": "https://url-user:url-secret@attic.example/cache",
            },
        )
        require(
            result.returncode == 64
            and "embedded credentials" in result.stderr
            and "url-user" not in result.stdout + result.stderr
            and "url-secret" not in result.stdout + result.stderr,
            "metadata accepted or disclosed cache URL userinfo",
        )
        require(
            event_log.read_text(encoding="utf-8") == ""
            and not embedded_credential_path.exists(),
            "metadata built or published after rejecting cache URL userinfo",
        )
        require_mask_only_output(result, "embedded cache URL credential rejection")
        cases += 1

        failed_metadata_path = temp / "metadata-build-failed.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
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
        require_mask_only_output(result, "failed metadata build")
        cases += 1

        no_push_metadata_path = temp / "metadata-no-push.json"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "metadata",
            "--no-push",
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
            curl_stdin_log.read_text(encoding="utf-8") == "",
            "no-push metadata sent a private authorization header",
        )
        require_exact_curl_argv(authenticated=False)
        require(
            event_log.read_text(encoding="utf-8").splitlines()
            == [
                "nix:build -L .#packages.x86_64-linux.default --no-link --print-out-paths",
                f"curl:{CURL_PUBLIC_ARGS}",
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
            curl_log.read_text(encoding="utf-8").splitlines() == [CURL_PUBLIC_ARGS],
            "stats queried the wrong narinfo URL or curl flags",
        )
        require(
            curl_stdin_log.read_text(encoding="utf-8") == "",
            "public stats sent a private authorization header",
        )
        require_exact_curl_argv(authenticated=False)
        cases += 1

        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "stats",
            "/nix/store/aaaaaaaa-first",
            env_updates={
                "ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor/",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1048576"
                ),
            },
        )
        require(
            result.returncode == 0, f"stats without FileSize failed: {result.stderr}"
        )
        require(
            result.stdout.splitlines()
            == [
                "pkg_narinfo_url=https://attic.example/agent-harbor/aaaaaaaa.narinfo",
                "pkg_nar_size=1.0MiB",
                "pkg_file_size=N/A",
                "pkg_closure_size=196.7 MiB",
                "pkg_closure_count=2",
            ],
            f"stats without FileSize returned unexpected output: {result.stdout!r}",
        )
        require_exact_curl_argv(authenticated=False)
        require(
            curl_stdin_log.read_text(encoding="utf-8") == "",
            "public stats without FileSize sent a private authorization header",
        )
        cases += 1

        stats_output = temp / "stats-output.txt"
        reset_fake_logs()
        result = run_helper(
            fake_bin,
            nix_log,
            "stats",
            "/nix/store/aaaaaaaa-first",
            env_updates={
                "ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor/",
                "GITHUB_OUTPUT": str(stats_output),
                "TEST_NARINFO_BODY": "NarSize: 1\nFileSize: invalid",
            },
        )
        require(
            result.returncode == 65,
            "standalone stats accepted malformed private-cache metadata",
        )
        require(
            not stats_output.exists(),
            "standalone stats published partial GitHub output before validation",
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
            "--deployment-url",
            "https://preview.example",
        )
        require(result.returncode == 0, f"comment helper failed: {result.stderr}")
        # The install script embeds no store paths (IS-M2): the summary carries
        # the job statuses and the preview URL, and no package statistics.
        require(
            "## Nix CI Results" in result.stdout
            and "| build | success |" in result.stdout
            and "**Install Script URL:** https://preview.example" in result.stdout
            and "/nix/store/" not in result.stdout,
            "comment helper did not produce the job-status summary",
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

        require(
            not list(temp.glob("agent-harbor-narinfo.*")),
            "narinfo response staging left a temporary file behind",
        )

    return cases


def executable_retry_mutation_tests() -> int:
    """Kill retry-policy mutations with the same real-process success oracle."""
    helper = HELPER_PATH.read_text(encoding="utf-8")
    mutations = (
        ("one attempt", "max_attic_retries=3", "max_attic_retries=1"),
        ("two attempts", "max_attic_retries=3", "max_attic_retries=2"),
        ("four attempts", "max_attic_retries=3", "max_attic_retries=4"),
        ("wrong first delay", "attic_retry_delay=5", "attic_retry_delay=1"),
        ("wrong backoff", "attic_retry_delay * 2", "attic_retry_delay * 3"),
        ("no backoff", '          sleep "$attic_retry_delay"\n', ""),
        (
            "delay after last failure", "if [[ $attempt -lt $max_attic_retries ]]; then",
            "if true; then",
        ),
        ("continue after success", "        break\n", "        :\n"),
        (
            "delay after success", "        break\n",
            '        sleep 5\n        break\n',
        ),
        (
            "wrong terminal status",
            '      error "Attic push failed after $max_attic_retries attempts"\n      return "$attic_status"',
            '      error "Attic push failed after $max_attic_retries attempts"\n      return 1',
        ),
        (
            "coerce exhausted upload to success", "if [[ $attic_pushed -ne 1 ]]; then",
            "if false; then",
        ),
        (
            "repeat login per attempt",
            "    for ((attempt = 1; attempt <= max_attic_retries; attempt++)); do\n",
            "    for ((attempt = 1; attempt <= max_attic_retries; attempt++)); do\n" + ATTIC_LOGIN_BLOCK,
        ),
        (
            "rebuild per attempt",
            "    for ((attempt = 1; attempt <= max_attic_retries; attempt++)); do\n",
            "    for ((attempt = 1; attempt <= max_attic_retries; attempt++)); do\n" + NIX_BUILD_BLOCK,
        ),
        (
            "drop a retried output path", '"$attic_cache" "${out_path_array[@]}"',
            '"$attic_cache" "${out_path_array[0]}"',
        ),
        (
            "leak credential in retry diagnostics", '          sleep "$attic_retry_delay"\n',
            '          echo "$ATTIC_TOKEN" >&2\n          sleep "$attic_retry_delay"\n',
        ),
    )
    with tempfile.TemporaryDirectory(prefix="ah-attic-retry-mutants-") as temp_name:
        for number, (label, needle, replacement) in enumerate(mutations):
            require(helper.count(needle) == 1, f"retry mutation fixture missed {label}")
            mutant = Path(temp_name) / f"retry-mutant-{number}.sh"
            write_executable(mutant, helper.replace(needle, replacement, 1))
            try:
                executable_helper_tests(retry_helper_path=mutant, retry_only=True)
            except ContractError as error:
                require(
                    "upload retry" in str(error),
                    f"retry mutant {label} failed outside the retry oracle: {error}",
                )
                print(f"rejected executable retry mutation {label}: {error}")
            else:
                raise ContractError(f"executable retry mutant survived: {label}")
    return len(mutations)


def executable_mutation_tests() -> int:
    """Execute hostile helper variants and prove the behavioral oracle rejects them."""

    mutations = 0
    helper_text = HELPER_PATH.read_text(encoding="utf-8")
    with tempfile.TemporaryDirectory(prefix="ah-attic-mutations-") as temp_name:
        temp = Path(temp_name)
        fake_bin = temp / "bin"
        fake_bin.mkdir()
        write_fake_sleep(fake_bin)
        nix_log = temp / "nix.log"
        attic_log = temp / "attic.log"
        curl_log = temp / "curl.log"
        curl_stdin_log = temp / "curl-stdin.log"
        event_log = temp / "events.log"
        process_violation_log = temp / "process-violations.log"

        write_executable(
            fake_bin / "nix",
            """#!/usr/bin/env bash
set -euo pipefail
token_count=0
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == *"$ATTIC_TOKEN"* ]]; then
    token_count=$((token_count + 1))
  fi
done
if [[ "$token_count" -gt 0 ]] &&
  ! { [[ "$token_count" -eq 1 && "$#" -eq 10 ]] &&
    [[ "$1" == shell && "$2" == --accept-flake-config && "$4" == -c ]] &&
    [[ "$5" == attic && "$6" == login && "$7" == --set-default ]] &&
    [[ "$8" == ci && "${10}" == "$ATTIC_TOKEN" ]]; }; then
  printf 'nix-token-placement\\n' >> "$TEST_PROCESS_VIOLATION_LOG"
  exit 99
fi
redacted_args=()
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == "$ATTIC_TOKEN" ]]; then
    arg='<redacted>'
  fi
  redacted_args+=("$arg")
done
printf '%s\\n' "${redacted_args[*]}" >> "$TEST_NIX_LOG"
printf 'nix:%s\\n' "${redacted_args[*]}" >> "$TEST_EVENT_LOG"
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
token_count=0
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == *"$ATTIC_TOKEN"* ]]; then
    token_count=$((token_count + 1))
  fi
done
if [[ "$token_count" -gt 0 ]] &&
  ! { [[ "$token_count" -eq 1 && "$#" -eq 5 ]] &&
    [[ "$1" == login && "$2" == --set-default && "$3" == ci ]] &&
    [[ "$5" == "$ATTIC_TOKEN" ]]; }; then
  printf 'attic-token-placement\\n' >> "$TEST_PROCESS_VIOLATION_LOG"
  exit 99
fi
redacted_args=()
for arg in "$@"; do
  if [[ -n "${ATTIC_TOKEN:-}" && "$arg" == "$ATTIC_TOKEN" ]]; then
    arg='<redacted>'
  fi
  redacted_args+=("$arg")
done
printf '%s\\n' "${redacted_args[*]}" >> "$TEST_ATTIC_LOG"
printf 'attic:%s\\n' "${redacted_args[*]}" >> "$TEST_EVENT_LOG"
""",
        )
        write_executable(
            fake_bin / "curl",
            """#!/usr/bin/env bash
set -euo pipefail
args=("$@")
header_stdin=''
has_fail=false
output_path=''
for ((index = 0; index < ${#args[@]}; index++)); do
  [[ "${args[$index]}" == '--fail' ]] && has_fail=true
  if [[ "${args[$index]}" == '--output' ]]; then
    output_path="${args[$((index + 1))]:-}"
  fi
  if [[ "${args[$index]}" == '--header' && "${args[$((index + 1))]:-}" == '@-' ]]; then
    header_stdin=$(cat)
  fi
done
printf '%s\\n' "${args[*]}" >> "$TEST_CURL_LOG"
printf '%s' "$header_stdin" > "$TEST_CURL_STDIN_LOG"
printf 'curl:%s\\n' "${args[*]}" >> "$TEST_EVENT_LOG"

emit_body() {
  if [[ -n "$output_path" ]]; then
    printf '%s\\n' "$1" > "$output_path"
  else
    printf '%s\\n' "$1"
  fi
}

body="${TEST_NARINFO_BODY:-}"
if [[ -z "$body" ]]; then
  body='StorePath: /nix/store/aaaaaaaa-first
NarSize: 1048576
FileSize: 524288'
fi
if [[ "${TEST_CURL_MODE:-}" == 'http-401' || ( -n "${TEST_REQUIRE_AUTH:-}" && "$header_stdin" != "Authorization: Bearer ${ATTIC_TOKEN:-}" ) ]]; then
  emit_body "$body"
  if [[ "$has_fail" == true ]]; then
    exit 22
  fi
  exit 0
fi
emit_body "$body"
""",
        )

        publisher_env = {
            "ATTIC_TOKEN": "contract-secret",
            "ATTIC_CACHE": "agent-harbor",
            "ATTIC_ENDPOINT": "https://attic.example/",
            "ATTIC_SUBSTITUTER": "https://attic.example/agent-harbor",
            "GITHUB_ACTIONS": "true",
            "TEST_CURL_STDIN_LOG": str(curl_stdin_log),
            "TEST_REQUIRE_AUTH": "1",
        }

        def reset_fake_logs() -> None:
            for log_path in (
                nix_log,
                attic_log,
                curl_log,
                curl_stdin_log,
                event_log,
                process_violation_log,
            ):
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

        require(
            ATTIC_LOGIN_BLOCK + ATTIC_PUSH_BLOCK in helper_text,
            "mutation fixture missed ordered login/push block",
        )

        result = run_mutant(
            helper_text.replace(ATTIC_LOGIN_BLOCK, "", 1),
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
            helper_text.replace(ATTIC_PUSH_BLOCK, "", 1),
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
            helper_text.replace(
                ATTIC_LOGIN_BLOCK + ATTIC_PUSH_BLOCK,
                ATTIC_PUSH_BLOCK + ATTIC_LOGIN_BLOCK,
                1,
            ),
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

        no_fail_output = temp / "mutant-no-fail.json"
        result = run_mutant(
            helper_text.replace("  --fail\n", "", 1),
            "metadata",
            "--output",
            str(no_fail_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_CURL_MODE": "http-401",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\n"
                    "NarSize: 1048576\nFileSize: 524288"
                ),
            },
        )
        require(
            result.returncode == 0 and no_fail_output.exists(),
            "removing curl --fail did not accept a valid-looking HTTP 401 body",
        )
        mutations += 1

        unauthenticated_fetch = (
            '    if curl "${NARINFO_CURL_ARGS[@]}" --output "$output_file" '
            '"$narinfo_url"; then\n'
        )
        result = run_mutant(
            helper_text.replace(AUTHENTICATED_NARINFO_BLOCK, unauthenticated_fetch, 1),
            "metadata",
            "--output",
            str(temp / "mutant-unauthenticated.json"),
            ".#packages.x86_64-linux.default",
            env_updates={**publisher_env, "TEST_NIX_SINGLE_OUTPUT": "1"},
        )
        require(
            result.returncode == 22
            and curl_stdin_log.read_text(encoding="utf-8") == "",
            "removing private narinfo authorization did not produce a 401",
        )
        mutations += 1

        argv_authorization_fetch = """    if
      curl "${NARINFO_CURL_ARGS[@]}" --output "$output_file" --header "Authorization: Bearer $bearer_token" "$narinfo_url"
    then
"""
        result = run_mutant(
            helper_text.replace(
                AUTHENTICATED_NARINFO_BLOCK, argv_authorization_fetch, 1
            ),
            "metadata",
            "--output",
            str(temp / "mutant-token-argv.json"),
            ".#packages.x86_64-linux.default",
            env_updates={**publisher_env, "TEST_NIX_SINGLE_OUTPUT": "1"},
        )
        require(
            "contract-secret" in curl_log.read_text(encoding="utf-8")
            and curl_stdin_log.read_text(encoding="utf-8") == "",
            "moving the token into curl argv did not produce the expected leak",
        )
        mutations += 1

        weak_uniqueness = helper_text.replace(
            "if (invalid || store_count != 1 || nar_count != 1 || file_count > 1)",
            "if (invalid || store_count < 1 || nar_count < 1 || file_count > 1)",
            1,
        )
        duplicate_output = temp / "mutant-duplicate-narinfo.json"
        result = run_mutant(
            weak_uniqueness,
            "metadata",
            "--output",
            str(duplicate_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\n"
                    "NarSize: 2\nFileSize: 3"
                ),
            },
        )
        require(
            result.returncode == 0 and duplicate_output.exists(),
            "weakening field uniqueness did not accept duplicate narinfo fields",
        )
        mutations += 1

        mandatory_file_size = helper_text.replace(
            "if (invalid || store_count != 1 || nar_count != 1 || file_count > 1)",
            "if (invalid || store_count != 1 || nar_count != 1 || file_count != 1)",
            1,
        )
        mandatory_file_output = temp / "mutant-mandatory-file-size.json"
        result = run_mutant(
            mandatory_file_size,
            "metadata",
            "--output",
            str(mandatory_file_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1048576"
                ),
            },
        )
        require(
            result.returncode == 65 and not mandatory_file_output.exists(),
            "restoring mandatory FileSize did not reject valid Attic narinfo without it",
        )
        mutations += 1

        permissive_file_count = helper_text.replace(
            "if (invalid || store_count != 1 || nar_count != 1 || file_count > 1)",
            "if (invalid || store_count != 1 || nar_count != 1 || file_count < 0)",
            1,
        )
        duplicate_file_output = temp / "mutant-duplicate-file-size.json"
        result = run_mutant(
            permissive_file_count,
            "metadata",
            "--output",
            str(duplicate_file_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\n"
                    "FileSize: 2\nFileSize: 3"
                ),
            },
        )
        require(
            result.returncode == 0 and duplicate_file_output.exists(),
            "permissive optional cardinality did not accept duplicate FileSize",
        )
        mutations += 1

        permissive_file_numeric = helper_text.replace(
            "/^FileSize: [0-9]+$/",
            "/^FileSize: [^[:space:]]+$/",
            1,
        )
        nonnumeric_file_output = temp / "mutant-nonnumeric-file-size.json"
        result = run_mutant(
            permissive_file_numeric,
            "metadata",
            "--output",
            str(nonnumeric_file_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\n"
                    "NarSize: 1\nFileSize: invalid"
                ),
            },
        )
        require(
            result.returncode == 0
            and '"file_size": "N/A"'
            in nonnumeric_file_output.read_text(encoding="utf-8"),
            "permissive optional numeric parsing did not accept malformed FileSize",
        )
        mutations += 1

        ignored_file_shadow = helper_text.replace(
            "/^[[:space:]]*FileSize([^[:alnum:]_]|$)/",
            "/^FileSize:/",
            1,
        )
        shadow_file_output = temp / "mutant-shadow-file-size.json"
        result = run_mutant(
            ignored_file_shadow,
            "metadata",
            "--output",
            str(shadow_file_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\nNarSize: 1\n FileSize: 2"
                ),
            },
        )
        require(
            result.returncode == 0
            and '"file_size": "N/A"' in shadow_file_output.read_text(encoding="utf-8"),
            "ignoring a shadow FileSize did not accept it as an absent field",
        )
        mutations += 1

        weak_numeric = helper_text.replace(
            "/^NarSize: [0-9]+$/",
            "/^NarSize: [^[:space:]]+$/",
            1,
        )
        nonnumeric_output = temp / "mutant-nonnumeric-narinfo.json"
        result = run_mutant(
            weak_numeric,
            "metadata",
            "--output",
            str(nonnumeric_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/aaaaaaaa-first\n"
                    "NarSize: invalid\nFileSize: 3"
                ),
            },
        )
        require(
            result.returncode == 0
            and '"nar_size": "N/A"' in nonnumeric_output.read_text(encoding="utf-8"),
            "weakening numeric validation did not accept a nonnumeric NarSize",
        )
        mutations += 1

        weak_store_match = helper_text.replace(
            '$0 != "StorePath: " expected_store_path', "0", 1
        )
        wrong_store_output = temp / "mutant-wrong-store.json"
        result = run_mutant(
            weak_store_match,
            "metadata",
            "--output",
            str(wrong_store_output),
            ".#packages.x86_64-linux.default",
            env_updates={
                **publisher_env,
                "TEST_NIX_SINGLE_OUTPUT": "1",
                "TEST_NARINFO_BODY": (
                    "StorePath: /nix/store/bbbbbbbb-wrong\nNarSize: 1\nFileSize: 2"
                ),
            },
        )
        require(
            result.returncode == 0 and wrong_store_output.exists(),
            "removing StorePath binding did not accept another store object's narinfo",
        )
        mutations += 1

        build_capture = METADATA_BUILD_BLOCK
        require(
            build_capture in helper_text,
            "mutation fixture missed metadata build capture",
        )
        early_stats = build_capture.replace(
            '  if store_path=$(cmd_build "${build_args[@]}"); then\n',
            '  read_narinfo_sizes "${cache_url}/preflight.narinfo" "/nix/store/preflight" "$ATTIC_TOKEN" >/dev/null\n'
            '  if store_path=$(cmd_build "${build_args[@]}"); then\n',
            1,
        )
        result = run_mutant(
            helper_text.replace(build_capture, early_stats, 1),
            "metadata",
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
    retry_mutations = executable_retry_mutation_tests()
    runner_cases = executable_ci_runner_tests()
    print(
        f"validated {callers} callers; rejected {mutations} source mutations and "
        f"{executable_mutations} executable mutations plus {retry_mutations} retry "
        f"mutations; ran {executable_cases} helper "
        f"cases and {runner_cases} CI runner cases"
    )


if __name__ == "__main__":
    main()
