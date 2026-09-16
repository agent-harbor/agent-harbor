#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Keep persistent Mac-runner checkout cleanup narrow and fail-closed."""

from __future__ import annotations

import copy
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
CLEANUP_NAME = "Clean stale macOS Nix outputs before checkout"
TOKEN_NAME = "Generate token for internal submodules"
CHECKOUT_NAME = "Checkout code with internal submodules"
MAC_PREFLIGHT_NAME = "Verify macOS toolchain"
EXPECTED_CLEANUP_RUN = '''set -euo pipefail
if [[ -z "${GITHUB_WORKSPACE:-}" || "$GITHUB_WORKSPACE" != /* || ! -d "$GITHUB_WORKSPACE" || -L "$GITHUB_WORKSPACE" ]]; then
  echo "::error::Invalid macOS checkout workspace" >&2
  exit 1
fi
case "$GITHUB_WORKSPACE" in
  */../*|*/..|*/./*|*/.|*//*)
    echo "::error::macOS checkout workspace contains path traversal" >&2
    exit 1
    ;;
esac
workspace="$(cd "$GITHUB_WORKSPACE" && pwd -P)"
if [[ "$workspace" == / ]]; then
  echo "::error::macOS checkout workspace resolves to root" >&2
  exit 1
fi
output="$workspace/nix-out"
if [[ -L "$output" ]]; then
  echo "::error::Generated Nix output path is a symlink" >&2
  exit 1
fi
if [[ -e "$output" ]]; then
  if [[ ! -d "$output" ]]; then
    echo "::error::Generated Nix output path is not a directory" >&2
    exit 1
  fi
  /usr/bin/find -P "$output" -type d -exec /bin/chmod u+w {} +
  /bin/rm -r "$output"
fi
'''
EXPECTED_CHECKOUT_INPUTS = {
    "clean": True,
    "submodules": "recursive",
    "token": "${{ steps.submodule-token.outputs.token }}",
    "persist-credentials": False,
}
EXPECTED_TOKEN_INPUTS = {
    "app-id": "${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
    "private-key": "${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
    "owner": "${{ github.repository_owner }}",
    "repositories": "agent-harbor\nagent-harbor-public\nplatform\n",
    "permission-contents": "read",
}
JOBS = (("nix-ci.yml", "build-devshell"), ("nix-ci.yml", "build-package"), ("ci.yml", "test"))


class ContractError(AssertionError):
    """The effective workflow admits an unsafe or skipped cleanup."""


class UniqueKeyLoader(yaml.SafeLoader):
    """Reject duplicate YAML keys before Actions can interpret them differently."""


def unique_mapping(loader: UniqueKeyLoader, node: yaml.MappingNode) -> dict:
    result: dict = {}
    for key_node, value_node in node.value:
        key = loader.construct_object(key_node)
        if key in result:
            raise ContractError(f"duplicate workflow key: {key}")
        result[key] = loader.construct_object(value_node)
    return result


UniqueKeyLoader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, unique_mapping)


def require(condition: bool, reason: str) -> None:
    if not condition:
        raise ContractError(reason)


def load_workflow(name: str) -> dict:
    result = yaml.load((WORKFLOWS / name).read_text(encoding="utf-8"), Loader=UniqueKeyLoader)
    require(isinstance(result, dict), f"{name}: not a workflow mapping")
    return result


def named_index(steps: list[dict], name: str, source: str) -> int:
    matches = [index for index, step in enumerate(steps) if step.get("name") == name]
    require(len(matches) == 1, f"{source}: exactly one {name!r} step required")
    return matches[0]


def validate_job(workflow: dict, name: str, job_name: str) -> None:
    source = f"{name}/{job_name}"
    job = workflow.get("jobs", {}).get(job_name)
    require(isinstance(job, dict), f"{source}: missing job")
    steps = job.get("steps")
    require(isinstance(steps, list) and all(isinstance(step, dict) for step in steps), f"{source}: missing steps")
    cleanup_index = named_index(steps, CLEANUP_NAME, source)
    token_index = named_index(steps, TOKEN_NAME, source)
    checkout_index = named_index(steps, CHECKOUT_NAME, source)
    require(cleanup_index < token_index < checkout_index, f"{source}: cleanup must precede token and checkout")

    if name == "nix-ci.yml":
        preflight_index = named_index(steps, MAC_PREFLIGHT_NAME, source)
        require(preflight_index < cleanup_index, f"{source}: Xcode preflight must precede cleanup")

    cleanup = steps[cleanup_index]
    require(
        cleanup == {
            "name": CLEANUP_NAME,
            "if": "runner.os == 'macOS'",
            "shell": "/bin/bash -e {0}",
            "run": EXPECTED_CLEANUP_RUN,
        },
        f"{source}: Mac-only cleanup must execute the exact validated generated-path script without masking",
    )
    token = steps[token_index]
    require(
        token == {
            "name": TOKEN_NAME,
            "id": "submodule-token",
            "uses": "actions/create-github-app-token@v3",
            "with": EXPECTED_TOKEN_INPUTS,
        },
        f"{source}: recursive checkout still needs the exact read-only private-source token",
    )
    checkout = steps[checkout_index]
    require(
        checkout == {
            "name": CHECKOUT_NAME,
            "uses": "actions/checkout@v5",
            "with": EXPECTED_CHECKOUT_INPUTS,
        },
        f"{source}: recursive checkout must clean and discard the exact token",
    )


def test_hostile_mutations(workflows: dict[str, dict]) -> int:
    rejected = 0
    for name, job_name in JOBS:
        source = f"{name}/{job_name}"
        for mutation in (
            "missing-cleanup",
            "cleanup-after-checkout",
            "conditional-skip",
            "failure-masked",
            "shell-masked",
            "broad-workspace-chmod",
            "broad-workspace-delete",
            "no-workspace-validation",
            "symlink-following-find",
            "ignore-delete-error",
            "checkout-not-clean",
            "checkout-not-recursive",
            "checkout-persist-token",
            "checkout-no-token",
        ):
            workflow = copy.deepcopy(workflows[name])
            steps = workflow["jobs"][job_name]["steps"]
            clean_index = named_index(steps, CLEANUP_NAME, source)
            checkout_index = named_index(steps, CHECKOUT_NAME, source)
            cleanup = steps[clean_index]
            checkout = steps[checkout_index]
            if mutation == "missing-cleanup":
                steps.pop(clean_index)
            elif mutation == "cleanup-after-checkout":
                steps.insert(checkout_index + 1, steps.pop(clean_index))
            elif mutation == "conditional-skip":
                cleanup["if"] = "false"
            elif mutation == "failure-masked":
                cleanup["continue-on-error"] = True
            elif mutation == "shell-masked":
                cleanup["shell"] = "bash"
            elif mutation == "broad-workspace-chmod":
                cleanup["run"] = cleanup["run"].replace(
                    '/usr/bin/find -P "$output" -type d -exec /bin/chmod u+w {} +',
                    '/bin/chmod -R u+w "$GITHUB_WORKSPACE"',
                )
            elif mutation == "broad-workspace-delete":
                cleanup["run"] = cleanup["run"].replace('/bin/rm -r "$output"', '/bin/rm -r "$workspace"')
            elif mutation == "no-workspace-validation":
                cleanup["run"] = cleanup["run"].replace('if [[ "$workspace" == / ]]; then', 'if [[ false ]]; then')
            elif mutation == "symlink-following-find":
                cleanup["run"] = cleanup["run"].replace('/usr/bin/find -P', '/usr/bin/find -L')
            elif mutation == "ignore-delete-error":
                cleanup["run"] = cleanup["run"].replace('/bin/rm -r "$output"', '/bin/rm -r "$output" || true')
            elif mutation == "checkout-not-clean":
                checkout["with"]["clean"] = False
            elif mutation == "checkout-not-recursive":
                checkout["with"]["submodules"] = False
            elif mutation == "checkout-persist-token":
                checkout["with"]["persist-credentials"] = True
            elif mutation == "checkout-no-token":
                checkout["with"].pop("token")
            else:
                raise ContractError(f"missing hostile mutation fixture: {mutation}")
            try:
                validate_job(workflow, name, job_name)
            except ContractError:
                rejected += 1
            else:
                raise ContractError(f"accepted unsafe mutation {source}/{mutation}")
    return rejected


def run_cleanup(workspace: str | None) -> subprocess.CompletedProcess[str]:
    # The protected workflow uses macOS system tools before Nix setup. The
    # contract also runs on NixOS CI, where /bin and /usr/bin do not exist;
    # substitute only those executable paths in this disposable runtime probe.
    commands = {
        "/usr/bin/find": "find",
        "/bin/chmod": "chmod",
        "/bin/rm": "rm",
    }
    script = EXPECTED_CLEANUP_RUN
    for system_path, command in commands.items():
        if not Path(system_path).exists():
            replacement = shutil.which(command)
            require(replacement is not None, f"missing runtime probe tool: {command}")
            script = script.replace(system_path, replacement)
    bash = "/bin/bash" if Path("/bin/bash").exists() else shutil.which("bash")
    require(bash is not None, "missing runtime probe bash")
    environment = os.environ.copy()
    environment.pop("BASH_ENV", None)
    environment.pop("ENV", None)
    environment.pop("GITHUB_WORKSPACE", None)
    if workspace is not None:
        environment["GITHUB_WORKSPACE"] = workspace
    return subprocess.run(
        [bash, "-e"],
        input=script,
        text=True,
        env=environment,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )


def test_runtime() -> int:
    cases = 0
    with tempfile.TemporaryDirectory(prefix="macos-checkout-hygiene-") as scratch:
        base = Path(scratch)
        workspace = base / "repo"
        workspace.mkdir()
        keep = workspace / ".git" / "keep"
        keep.parent.mkdir()
        keep.write_text("checkout preserved", encoding="utf-8")
        sibling = base / "other-user-data"
        sibling.mkdir()
        sentinel = sibling / "keep"
        sentinel.write_text("outside output preserved", encoding="utf-8")

        output = workspace / "nix-out"
        nested = output / "sandbox-tools" / "bin"
        nested.mkdir(parents=True)
        (nested / "read-only-tool").write_text("generated", encoding="utf-8")
        (output / "outside-symlink").symlink_to(sibling, target_is_directory=True)
        for directory in (nested, nested.parent, output):
            directory.chmod(0o500)
        result = run_cleanup(str(workspace))
        require(result.returncode == 0, f"read-only Nix cleanup failed: {result.stderr}")
        require(not output.exists() and keep.exists() and sentinel.exists(), "cleanup escaped generated output")
        cases += 1

        result = run_cleanup(str(workspace))
        require(result.returncode == 0 and keep.exists(), "absent generated output should be a safe no-op")
        cases += 1

        # /var -> /private/var is the common Darwin ancestor-symlink case:
        # the final workspace component is genuine, but pwd -P differs from
        # the runner's lexical environment path. It must still be accepted.
        real_parent = base / "real-parent"
        aliased_parent = base / "alias-parent"
        aliased_workspace = real_parent / "repo"
        aliased_workspace.mkdir(parents=True)
        aliased_parent.symlink_to(real_parent, target_is_directory=True)
        aliased_output = aliased_workspace / "nix-out"
        aliased_output.mkdir()
        require(run_cleanup(str(aliased_parent / "repo")).returncode == 0 and not aliased_output.exists(),
                "legitimate ancestor-symlink workspace failed cleanup")
        cases += 1

        for bad in (None, "relative-path", "/", f"{workspace}/.."):
            result = run_cleanup(bad)
            require(result.returncode != 0 and keep.exists() and sentinel.exists(), f"unsafe workspace accepted: {bad}")
            cases += 1

        workspace_symlink = base / "workspace-link"
        workspace_symlink.symlink_to(workspace, target_is_directory=True)
        require(run_cleanup(str(workspace_symlink)).returncode != 0, "symlink workspace accepted")
        cases += 1

        output.symlink_to(sibling, target_is_directory=True)
        require(run_cleanup(str(workspace)).returncode != 0 and sentinel.exists(), "symlink output accepted")
        output.unlink()
        cases += 1

        output.write_text("wrong output kind", encoding="utf-8")
        require(run_cleanup(str(workspace)).returncode != 0 and output.exists(), "non-directory output accepted")
        cases += 1

    return cases


def main() -> None:
    workflows = {name: load_workflow(name) for name in {item[0] for item in JOBS}}
    for name, job_name in JOBS:
        validate_job(workflows[name], name, job_name)
    rejected = test_hostile_mutations(workflows)
    runtime_cases = test_runtime()
    print(f"Mac checkout cleanup: {len(JOBS)} jobs, {rejected} hostile mutations rejected, {runtime_cases} runtime cases")


if __name__ == "__main__":
    main()
