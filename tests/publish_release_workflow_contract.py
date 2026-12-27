#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Pin the least-privilege, fail-closed shape of publish-release.yml.

`.github/workflows/publish-release.yml` holds the most powerful credentials in
the repository at once: a `contents: write` GITHUB_TOKEN, a GitHub App token
for the public release repository, and the Cloudflare R2 and Homebrew tap
secrets. This contract keeps each of its hardening invariants from quietly
regressing:

* no `${{ ... }}` expression inside a `run:` script. GitHub splices such an
  expression into the script source before the shell parses it, so an input
  value would run as code (script injection); values go through `env:`
  (https://docs.github.com/en/actions/reference/security/secure-use#use-an-intermediate-environment-variable);
* the first step rejects malformed inputs, which is proven by executing it;
* default-deny workflow permissions, and exactly `contents: write` +
  `actions: read` for the job;
* the checkout does not persist the job token into .git/config
  (https://github.com/actions/checkout#usage, `persist-credentials`);
* only the three GitHub API steps receive the job token, and only the public
  upload step receives the App token, each through its own step `env:`;
* only builds of commits on a release ref are published (DBISO-M1,
  specs/Local-State-Channels.md § Build channels): a full-history checkout,
  then, before any download, a step that resolves each run's head commit and
  runs scripts/check-release-ref-ancestry.sh on them without the job token.
  The job simulation runs it against a fake checker and proves that a failed
  check publishes nothing. Between the checkout and that step,
  scripts/deinit-unrequested-submodules.sh removes the submodule worktrees a
  reused persistent-runner workspace keeps from an earlier job, which the
  clean-tree check would otherwise report; the simulation runs the real
  script, and tests/release_channel_ancestry_contract.py proves what it does
  against a stale submodule worktree;
* the App token is scoped to the one public repository and to
  `contents: write` (https://github.com/actions/create-github-app-token#inputs);
* every expected artifact must download. The download step is executed
  against a fake `gh` to prove the exact artifact set per mode, and that a
  missing artifact fails the job after all others were attempted. The one
  exception is `allow_missing_arm64`: with it set, and only then, an absent
  arm64 artifact is left out and named in a warning; any other absence
  still fails;
* every mode is internally consistent. `check_job_runs` executes the whole
  job, step by step with each step's real `if:` and `env:`, against fake
  `gh`, `nix` (with the `just` and `7zz` it provides), `rclone` and Homebrew
  staging, but with the REAL Cloudflare R2 upload scripts. It proves that `r2_only` is a complete R2 publish (both
  the Linux portable and the macOS uploads succeed, which needs the macOS
  artifacts downloaded) that touches neither GitHub releases nor Homebrew,
  that a full publish reaches every target, and that `dry_run` publishes
  nothing. The simulation runs the REAL fleet-name scan on the downloaded
  artifacts, and proves that a host name in one of them publishes nothing;
* Homebrew is not best-effort: a staging failure fails the job, and a
  missing tap credential fails it before anything is published.

Each invariant is also proven to be enforced: `mutation_suite` applies a
regression to the real workflow text and requires the contract to reject it.
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from typing import Any, Callable

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "publish-release.yml"

JOB = "publish"
JOB_PERMISSIONS = {"contents": "write", "actions": "read"}

VALIDATE_STEP = "Validate inputs"
ANCESTRY_STEP = "Check release ref ancestry of the published runs"
ANCESTRY_SCRIPT = "scripts/check-release-ref-ancestry.sh"
NORMALISE_STEP = "Drop submodule worktrees left by earlier jobs"
NORMALISE_SCRIPT = "scripts/deinit-unrequested-submodules.sh"
# The head commit the fake `gh api` reports for every run.
FAKE_HEAD_SHA = "0123456789abcdef0123456789abcdef01234567"
DOWNLOAD_STEP = "Download release artifacts"
FLEET_NAMES_STEP = "Refuse internal fleet host names in every artifact to publish"
# The real scan and the two lists it reads.
FLEET_NAMES_FILES = (
    "scripts/check-release-fleet-names.py",
    "scripts/release-fleet-names.txt",
    "scripts/release-fleet-names-unreadable-allowed.txt",
)
# Matches the list's patterns, and is no machine's name.
FAKE_FLEET_NAME = "gpu-server-000"
PRIVATE_RELEASE_STEP = "Create GitHub Release in private repo"
APP_TOKEN_STEP = "Generate token for public repo"
PUBLIC_RELEASE_STEP = "Upload release to public repository"

CHECKOUT_ACTION = "actions/checkout@"
APP_TOKEN_ACTION = "actions/create-github-app-token@"
JOB_TOKEN_REFERENCES = ("secrets.GITHUB_TOKEN", "github.token")
APP_TOKEN_REFERENCE = "steps.app-token.outputs.token"

# The exact `with:` of the App token step. `owner` and `repositories` come
# from the validated public repository, so the token covers only that one.
APP_TOKEN_INPUTS = {
    "app-id": "${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
    "private-key": "${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
    "owner": "${{ steps.inputs.outputs.public-repo-owner }}",
    "repositories": "${{ steps.inputs.outputs.public-repo-name }}",
    "permission-contents": "write",
}

LINUX_RUN = "111"
WINDOWS_RUN = "222"
# A separate macOS run (macos_run_id); unset, the macOS pair comes from LINUX_RUN.
MACOS_RUN = "333"
MACOS_ARTIFACTS = {"macos-cli-tarball", "macos-dmg"}
# What the two Cloudflare R2 upload steps read: `r2_only` downloads exactly
# this, because it runs both of them.
R2_ARTIFACTS = [
    (LINUX_RUN, "portable-linux-x86_64"),
    (LINUX_RUN, "portable-linux-aarch64"),
    (LINUX_RUN, "macos-cli-tarball"),
    (LINUX_RUN, "macos-dmg"),
]
FULL_ARTIFACTS = R2_ARTIFACTS + [
    (LINUX_RUN, "static-linux-x86_64"),
    (LINUX_RUN, "linux-packages"),
    (LINUX_RUN, "electron-linux-x64"),
    (LINUX_RUN, "electron-linux-arm64"),
    (LINUX_RUN, "install-script"),
    (WINDOWS_RUN, "electron-windows-x64"),
    (WINDOWS_RUN, "electron-windows-arm64"),
]

# The artifacts `allow_missing_arm64` may leave out: the best-effort arm64
# builds of release.yml. The macOS artifacts are arm64 too, but required.
ARM64_ARTIFACTS = {"portable-linux-aarch64", "electron-linux-arm64", "electron-windows-arm64"}

HOMEBREW_STEP = "Stage macOS CLI in Homebrew tap"
HOMEBREW_SECRET = "HOMEBREW_TAP_SSH_KEY"
HOMEBREW_SCRIPT = "scripts/stage-homebrew-tap-release-assets.sh"
# The real upload scripts the job simulation runs (against a fake rclone).
R2_SCRIPTS = (
    "scripts/upload-linux-portable-cloudflare.sh",
    "scripts/upload-macos-cloudflare.sh",
)

SIM_TAG = "v0.6.1"
SIM_VERSION = SIM_TAG.removeprefix("v")
SIM_PUBLIC_REPO = "agent-harbor/agent-harbor-public"
# The file each artifact holds, as the producing jobs in release.yml name it
# (their upload-artifact `path:` globs). The real R2 scripts select by these
# names, so the simulation materialises them instead of placeholders.
ARTIFACT_FILES = {
    "portable-linux-x86_64": f"agent-harbor-portable-{SIM_VERSION}-x86_64-linux.tar.gz",
    "portable-linux-aarch64": f"agent-harbor-portable-{SIM_VERSION}-aarch64-linux.tar.gz",
    "macos-cli-tarball": "ah-macos-arm64.tar.gz",
    "macos-dmg": f"AgentHarbor-{SIM_VERSION}-arm64.dmg",
}
# Every object a publish must write to R2: versioned and `latest` paths for
# the Linux portable tarballs and for the macOS CLI tarball and DMG. The
# `latest` aliases are what install.sh downloads, so a publish that skips a
# platform leaves that platform's `latest` pointing at an older release.
R2_BUCKET = "r2:downloads-agent-harbor"
EXPECTED_R2_OBJECTS = {
    f"{R2_BUCKET}/{path}"
    for path in (
        f"linux/v{SIM_VERSION}/agent-harbor-portable-{SIM_VERSION}-x86_64-linux.tar.gz",
        "linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz",
        f"linux/v{SIM_VERSION}/agent-harbor-portable-{SIM_VERSION}-aarch64-linux.tar.gz",
        "linux/latest/agent-harbor-portable-latest-aarch64-linux.tar.gz",
        f"macos/v{SIM_VERSION}/ah-macos-arm64.tar.gz",
        "macos/latest/ah-macos-arm64.tar.gz",
        f"macos/v{SIM_VERSION}/AgentHarbor-{SIM_VERSION}-arm64.dmg",
        "macos/latest/AgentHarbor-latest-arm64.dmg",
    )
}
EXPECTED_RELEASES = [
    f"create {SIM_TAG} agent-harbor/agent-harbor",
    f"create {SIM_TAG} {SIM_PUBLIC_REPO}",
]

VALID_INPUTS = {
    "TAG": "v0.6.1",
    "RUN_ID": "35569817305",
    "MACOS_RUN_ID": "",
    "WINDOWS_RUN_ID": "35542793315",
    "PUBLIC_REPO": "agent-harbor/agent-harbor-public",
}
# Each entry must make the validation step fail.
INVALID_INPUTS = [
    {"TAG": ""},
    {"TAG": "0.6.1"},
    {"TAG": "v0.6"},
    {"TAG": "v01.6.1"},
    {"TAG": "v0.6.1; id"},
    {"TAG": 'v0.6.1"; touch pwned; "'},
    {"TAG": "v0.6.1$(id)"},
    {"TAG": "v0.6.1\nv0.6.2"},
    {"TAG": "v0.6.1-"},
    {"TAG": "v0.6.1-rc..1"},
    {"RUN_ID": ""},
    {"RUN_ID": "0"},
    {"RUN_ID": "123abc"},
    {"RUN_ID": "$(id)"},
    {"WINDOWS_RUN_ID": "-1"},
    {"MACOS_RUN_ID": "0"},
    {"MACOS_RUN_ID": "1 2"},
    {"MACOS_RUN_ID": "$(touch pwned)"},
    {"WINDOWS_RUN_ID": "1 2"},
    {"PUBLIC_REPO": ""},
    {"PUBLIC_REPO": "agent-harbor"},
    {"PUBLIC_REPO": "agent-harbor/a/b"},
    {"PUBLIC_REPO": "agent-harbor/.."},
    {"PUBLIC_REPO": "-x/agent-harbor-public"},
    {"PUBLIC_REPO": "agent-harbor/agent harbor"},
]
VALID_TAGS = ["v0.6.1", "v10.20.30", "v0.3.20-rc.1", "v1.0.0-beta-2.x"]

# `cmd || <no-op>` turns a failure into success. The release steps' `|| {`
# create-or-upload fallback is a real alternative, not a no-op, and is allowed.
SWALLOWED_FAILURES = [
    re.compile(r"\|\|\s*true\b"),
    re.compile(r"\|\|\s*:"),
    re.compile(r"\|\|\s*echo\b"),
    re.compile(r"\|\|\s*exit\s+0\b"),
]

# The shell GitHub Actions runs an unspecified `run:` with, plus pipefail as
# with `shell: bash`: https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstepsshell
BASH = ["bash", "--noprofile", "--norc", "-eo", "pipefail"]

# Records every `gh run download` and materialises a file for the artifact,
# unless it is listed in FAKE_GH_MISSING (then it fails like a missing one).
# The file is named by the "<artifact> <file>" lines of FAKE_GH_FILES, else
# `<artifact>.bin`. The artifact FAKE_GH_LEAKING also contains the text
# FAKE_GH_LEAK. `gh release create|upload` is recorded as
# "<verb> <tag> <repo>" in FAKE_GH_RELEASES.
FAKE_GH = """#!/usr/bin/env bash
set -euo pipefail
if [[ -z "${GH_TOKEN:-}" ]]; then
  echo "fake gh: GH_TOKEN is not set" >&2
  exit 98
fi
case "$1 $2" in
  "run download") ;;
  "api repos/agent-harbor/agent-harbor/actions/runs/"*)
    [[ "$3 $4" == "--jq .head_sha" ]] || { echo "fake gh: unexpected api query: $*" >&2; exit 97; }
    printf '%s\n' "${FAKE_GH_HEAD_SHA}"
    exit 0
    ;;
  "release create" | "release upload")
    verb="$2" tag="$3" repo=""
    shift 3
    while (($#)); do
      case "$1" in
        --repo) repo="$2"; shift 2 ;;
        *) shift ;;
      esac
    done
    printf '%s %s %s\\n' "$verb" "$tag" "$repo" >>"$FAKE_GH_RELEASES"
    exit 0
    ;;
  *)
    echo "fake gh: unexpected command: $*" >&2
    exit 97
    ;;
esac
run_id="$3"
shift 3
name="" dir=""
while (($#)); do
  case "$1" in
    -n) name="$2"; shift 2 ;;
    --dir) dir="$2"; shift 2 ;;
    --repo) shift 2 ;;
    *) echo "fake gh: unexpected argument: $1" >&2; exit 97 ;;
  esac
done
printf '%s %s\\n' "$run_id" "$name" >>"$FAKE_GH_LOG"
for missing in ${FAKE_GH_MISSING:-}; do
  if [[ "$missing" == "$name" ]]; then
    echo "no artifact matches any of the names or patterns provided" >&2
    exit 1
  fi
done
file="$name.bin"
while read -r artifact artifact_file; do
  if [[ "$artifact" == "$name" ]]; then
    file="$artifact_file"
  fi
done <<<"${FAKE_GH_FILES:-}"
mkdir -p "$dir"
printf '%s\\n' "$name" >"$dir/$file"
if [[ "$name" == "${FAKE_GH_LEAKING:-}" ]]; then
  printf 'built on %s\\n' "$FAKE_GH_LEAK" >>"$dir/$file"
fi
"""

# `nix develop [flags] -c <command...>` and `nix shell [flags] <package...> -c
# <command...>` run <command...>. The dev shell only puts rclone on PATH, which
# the fake below already is. `nix shell` adds the fakes of the packages it is
# asked for, from $FAKE_NIX_PACKAGES/<package>/, and names all the packages it is
# asked for in $FAKE_NIX_ASKED.
FAKE_NIX = """#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == "develop" || "$1" == "shell" ]] || { echo "fake nix: unexpected command: $*" >&2; exit 97; }
while (($#)) && [[ "$1" != "-c" ]]; do
  if [[ "$1" == "nixpkgs#"* && -d "$FAKE_NIX_PACKAGES/${1#nixpkgs#}" ]]; then
    PATH="$FAKE_NIX_PACKAGES/${1#nixpkgs#}:$PATH"
  fi
  FAKE_NIX_ASKED="${FAKE_NIX_ASKED:-} $1 "
  shift
done
(($#)) || { echo "fake nix: no -c command" >&2; exit 97; }
shift
export FAKE_NIX_ASKED
exec "$@"
"""

# Runs the one recipe the job uses, as the Justfile does: the REAL scan. A fake,
# because the repository's Justfile does not load in the simulated workspace.
# The test's own PATH has a python3, and the simulated artifacts need neither
# bsdtar nor zstd, so it refuses a step that does not ask for what a release
# runner may lack.
FAKE_JUST = """#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == "check-release-fleet-names" ]] || { echo "fake just: unexpected recipe: $*" >&2; exit 97; }
for package in python3 _7zz libarchive zstd; do
  if [[ "${FAKE_NIX_ASKED:-}" != *" nixpkgs#$package "* ]]; then
    echo "fake just: the scan needs nixpkgs#$package" >&2
    exit 97
  fi
done
shift
exec python3 -I scripts/check-release-fleet-names.py "$@"
"""

# "Opens" a simulated DMG, a text file, by copying it to the output directory:
# `7zz x -y -bd -o<dir> <file>`.
FAKE_7ZZ = """#!/usr/bin/env bash
set -euo pipefail
[[ $# == 5 && "$1 $2 $3" == "x -y -bd" && "$4" == -o* ]] || { echo "fake 7zz: unexpected arguments: $*" >&2; exit 97; }
cp -- "$5" "${4#-o}/contents"
"""

# Records the destination (last argument) of every `rclone copyto`.
FAKE_RCLONE = """#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == "copyto" ]] || { echo "fake rclone: unexpected command: $*" >&2; exit 97; }
printf '%s\\n' "${@: -1}" >>"$FAKE_RCLONE_LOG"
"""

# Stands in for the Homebrew staging script. Like the real one, it needs the
# tap SSH key and the arm64 CLI tarball; it exits FAKE_HOMEBREW_STATUS.
FAKE_HOMEBREW = """#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >>"$FAKE_HOMEBREW_LOG"
if [[ -z "${HOMEBREW_TAP_SSH_KEY:-}" ]]; then
  echo "[ERROR] HOMEBREW_TAP_SSH_KEY is required for SSH tap remotes" >&2
  exit 1
fi
tarball_dir=""
while (($#)); do
  case "$1" in
    --tarball-dir) tarball_dir="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if [[ ! -f "$tarball_dir/ah-macos-arm64.tar.gz" ]]; then
  echo "[ERROR] Missing required arm64 tarball" >&2
  exit 1
fi
exit "${FAKE_HOMEBREW_STATUS:-0}"
"""


# Stands in for scripts/check-release-ref-ancestry.sh (which needs a real
# full-history checkout, and has its own contract in
# tests/release_channel_ancestry_contract.py). It records its arguments and
# exits FAKE_ANCESTRY_STATUS; it fails if it was handed the job token.
FAKE_ANCESTRY = """#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${GH_TOKEN:-}" ]]; then
  echo "fake ancestry check: the job token reached a repository script" >&2
  exit 96
fi
printf '%s\\n' "$*" >>"$FAKE_ANCESTRY_LOG"
exit "${FAKE_ANCESTRY_STATUS:-0}"
"""


class ContractError(Exception):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def load(text: str) -> dict[str, Any]:
    try:
        # BaseLoader keeps every scalar a string, so `false` stays "false" and
        # `{}` stays an empty mapping, exactly as written.
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"invalid YAML: {error}") from error
    require(isinstance(workflow, dict), "workflow must be a mapping")
    return workflow


def steps_of(workflow: dict[str, Any]) -> list[dict[str, Any]]:
    jobs = workflow.get("jobs") or {}
    require(list(jobs) == [JOB], f"expected exactly one job `{JOB}`")
    steps = jobs[JOB].get("steps") or []
    require(isinstance(steps, list) and steps, "the job has no steps")
    return steps


def step_named(steps: list[dict[str, Any]], name: str) -> dict[str, Any]:
    matches = [step for step in steps if step.get("name") == name]
    require(len(matches) == 1, f"expected exactly one step named {name!r}")
    return matches[0]


def step_label(index: int, step: dict[str, Any]) -> str:
    return str(step.get("name") or step.get("uses") or f"step {index}")


def referencing_steps(steps: list[dict[str, Any]], needles: tuple[str, ...]) -> set[str]:
    return {
        step_label(index, step)
        for index, step in enumerate(steps)
        if any(needle in json.dumps(step) for needle in needles)
    }


def validate_static(text: str) -> None:
    workflow = load(text)
    steps = steps_of(workflow)
    job = workflow["jobs"][JOB]

    require(
        workflow.get("permissions") == {},
        "workflow-level `permissions: {}` must deny by default",
    )
    require(
        job.get("permissions") == JOB_PERMISSIONS,
        f"job permissions must be exactly {JOB_PERMISSIONS}",
    )
    require(
        "env" not in workflow and "env" not in job,
        "no workflow- or job-level `env:`; credentials go to single steps",
    )

    for index, step in enumerate(steps):
        run = step.get("run")
        if run is None:
            continue
        label = step_label(index, step)
        require(
            "${{" not in run,
            f"{label}: `${{{{ ... }}}}` inside `run:` is a script-injection "
            "sink; pass the value through `env:`",
        )
        for swallow in SWALLOWED_FAILURES:
            require(
                not swallow.search(run),
                f"{label}: `{swallow.pattern}` would let a release ship with a "
                "silent failure",
            )

    require(
        steps[0].get("name") == VALIDATE_STEP and steps[0].get("id") == "inputs",
        f"the first step must be `{VALIDATE_STEP}` (id: inputs)",
    )

    checkouts = [s for s in steps if str(s.get("uses", "")).startswith(CHECKOUT_ACTION)]
    require(len(checkouts) == 1, "expected exactly one checkout")
    require(
        (checkouts[0].get("with") or {}).get("persist-credentials") == "false",
        "the checkout must not persist the job token (`persist-credentials: false`)",
    )
    require(
        (checkouts[0].get("with") or {}).get("fetch-depth") == "0",
        "the checkout must fetch full history (`fetch-depth: 0`) for the "
        "release-ref ancestry check",
    )
    labels = [step_label(index, step) for index, step in enumerate(steps)]
    checkout_index = steps.index(checkouts[0])
    require(
        ANCESTRY_STEP in labels
        and checkout_index < labels.index(ANCESTRY_STEP) < labels.index(DOWNLOAD_STEP),
        f"{ANCESTRY_STEP!r} must run after the checkout and before {DOWNLOAD_STEP!r}",
    )
    require(
        NORMALISE_STEP in labels
        and checkout_index < labels.index(NORMALISE_STEP) < labels.index(ANCESTRY_STEP),
        f"{NORMALISE_STEP!r} must run after the checkout and before {ANCESTRY_STEP!r}: "
        "a reused persistent-runner workspace keeps an earlier job's submodule "
        "worktrees, which the clean-tree check reports",
    )
    normalise = step_named(steps, NORMALISE_STEP)
    require(
        "if" not in normalise
        and "env" not in normalise
        and str(normalise.get("run", "")).strip() == NORMALISE_SCRIPT,
        f"{NORMALISE_STEP}: must run exactly {NORMALISE_SCRIPT}, in every mode, "
        "with no step `env:`",
    )
    ancestry = step_named(steps, ANCESTRY_STEP)
    require(
        "if" not in ancestry,
        f"{ANCESTRY_STEP}: must run in every mode (no `if:`)",
    )
    require(
        f"env -u GH_TOKEN {ANCESTRY_SCRIPT} --require-clean" in ancestry.get("run", ""),
        f"{ANCESTRY_STEP}: must run {ANCESTRY_SCRIPT} --require-clean without the job token",
    )

    job_token_steps = referencing_steps(steps, JOB_TOKEN_REFERENCES)
    require(
        job_token_steps == {ANCESTRY_STEP, DOWNLOAD_STEP, PRIVATE_RELEASE_STEP},
        f"only {ANCESTRY_STEP!r}, {DOWNLOAD_STEP!r} and {PRIVATE_RELEASE_STEP!r} "
        f"may receive the job token, found {sorted(job_token_steps)}",
    )
    app_token_steps = referencing_steps(steps, (APP_TOKEN_REFERENCE,))
    require(
        app_token_steps == {PUBLIC_RELEASE_STEP},
        f"only {PUBLIC_RELEASE_STEP!r} may receive the App token, "
        f"found {sorted(app_token_steps)}",
    )
    for name in (ANCESTRY_STEP, DOWNLOAD_STEP, PRIVATE_RELEASE_STEP, PUBLIC_RELEASE_STEP):
        env = step_named(steps, name).get("env") or {}
        tokens = [key for key, value in env.items() if "token" in value.lower()]
        require(tokens == ["GH_TOKEN"], f"{name}: the token must arrive as env GH_TOKEN")

    app_token = step_named(steps, APP_TOKEN_STEP)
    require(
        str(app_token.get("uses", "")).startswith(APP_TOKEN_ACTION)
        and app_token.get("id") == "app-token",
        f"{APP_TOKEN_STEP}: must be {APP_TOKEN_ACTION}* with id app-token",
    )
    require(
        app_token.get("with") == APP_TOKEN_INPUTS,
        f"{APP_TOKEN_STEP}: inputs must be exactly {APP_TOKEN_INPUTS} "
        "(one repository, contents: write only)",
    )


def run_script(script: str, env: dict[str, str], cwd: Path) -> subprocess.CompletedProcess[str]:
    script_path = cwd / "step.sh"
    script_path.write_text(script, encoding="utf-8", newline="\n")
    return subprocess.run(
        [*BASH, str(script_path)],
        cwd=cwd,
        env={**os.environ, **env},
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )


def check_validation_step(text: str) -> None:
    script = step_named(steps_of(load(text)), VALIDATE_STEP)["run"]
    with tempfile.TemporaryDirectory(prefix="publish-release-inputs-") as tmp:
        cwd = Path(tmp)
        output = cwd / "github-output"

        def attempt(overrides: dict[str, str]) -> subprocess.CompletedProcess[str]:
            output.write_text("", encoding="utf-8")
            return run_script(
                script,
                {**VALID_INPUTS, **overrides, "GITHUB_OUTPUT": str(output)},
                cwd,
            )

        result = attempt({"MACOS_RUN_ID": "35569817306"})
        require(
            result.returncode == 0,
            f"{VALIDATE_STEP}: rejected a numeric macos_run_id: {result.stdout}{result.stderr}",
        )
        for tag in VALID_TAGS:
            result = attempt({"TAG": tag})
            require(
                result.returncode == 0,
                f"{VALIDATE_STEP}: rejected valid tag {tag!r}: {result.stdout}{result.stderr}",
            )
        require(
            output.read_text(encoding="utf-8").splitlines()
            == [
                "public-repo=agent-harbor/agent-harbor-public",
                "public-repo-owner=agent-harbor",
                "public-repo-name=agent-harbor-public",
            ],
            f"{VALIDATE_STEP}: wrong public repository outputs",
        )
        for overrides in INVALID_INPUTS:
            result = attempt(overrides)
            require(
                result.returncode != 0,
                f"{VALIDATE_STEP}: accepted invalid input {overrides!r}",
            )
        require(not (cwd / "pwned").exists(), f"{VALIDATE_STEP}: an input ran as code")


def check_download_step(text: str) -> None:
    script = step_named(steps_of(load(text)), DOWNLOAD_STEP)["run"]

    def attempt(
        r2_only: str,
        missing: str = "",
        allow_missing_arm64: str = "false",
        macos_run: str = "",
    ) -> tuple[int, list[tuple[str, str]], str]:
        with tempfile.TemporaryDirectory(prefix="publish-release-download-") as tmp:
            cwd = Path(tmp)
            bin_dir = cwd / "bin"
            bin_dir.mkdir()
            fake_gh = bin_dir / "gh"
            fake_gh.write_text(FAKE_GH, encoding="utf-8", newline="\n")
            fake_gh.chmod(0o755)
            log = cwd / "gh.log"
            log.write_text("", encoding="utf-8")
            result = run_script(
                script,
                {
                    "PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}",
                    "FAKE_GH_LOG": str(log),
                    "FAKE_GH_MISSING": missing,
                    "GH_TOKEN": "fake",
                    "R2_ONLY": r2_only,
                    "ALLOW_MISSING_ARM64": allow_missing_arm64,
                    "RUN_ID": LINUX_RUN,
                    "MACOS_RUN_ID": macos_run,
                    "WINDOWS_RUN_ID": WINDOWS_RUN,
                },
                cwd,
            )
            calls = [
                tuple(line.split(" ", 1))
                for line in log.read_text(encoding="utf-8").splitlines()
            ]
            return result.returncode, calls, result.stdout + result.stderr

    for r2_only, expected in (("false", FULL_ARTIFACTS), ("true", R2_ARTIFACTS)):
        status, calls, out = attempt(r2_only)
        require(status == 0, f"{DOWNLOAD_STEP} (r2_only={r2_only}) failed: {out}")
        require(
            sorted(calls) == sorted(expected),
            f"{DOWNLOAD_STEP} (r2_only={r2_only}) downloads {sorted(calls)}, "
            f"expected exactly {sorted(expected)}",
        )

    for r2_only, expected, missing in (
        ("false", FULL_ARTIFACTS, "macos-dmg"),
        ("false", FULL_ARTIFACTS, "portable-linux-x86_64 electron-windows-arm64"),
        ("true", R2_ARTIFACTS, "portable-linux-aarch64"),
        ("true", R2_ARTIFACTS, "macos-cli-tarball"),
    ):
        status, calls, out = attempt(r2_only, missing)
        require(
            status != 0,
            f"{DOWNLOAD_STEP} (r2_only={r2_only}) succeeded with {missing} missing",
        )
        require(
            sorted(calls) == sorted(expected),
            f"{DOWNLOAD_STEP}: must still attempt every artifact to report all "
            f"missing ones, attempted {sorted(calls)}",
        )
        for name in missing.split():
            require(name in out, f"{DOWNLOAD_STEP}: missing {name} was not reported")

    # macos_run_id moves the macOS pair, and only it, to its own run.
    for r2_only, expected in (("false", FULL_ARTIFACTS), ("true", R2_ARTIFACTS)):
        moved = [
            (MACOS_RUN if name in MACOS_ARTIFACTS else run, name) for run, name in expected
        ]
        status, calls, out = attempt(r2_only, macos_run=MACOS_RUN)
        require(status == 0, f"{DOWNLOAD_STEP} (r2_only={r2_only}, macos_run_id) failed: {out}")
        require(
            sorted(calls) == sorted(moved),
            f"{DOWNLOAD_STEP} (r2_only={r2_only}, macos_run_id) downloads "
            f"{sorted(calls)}, expected exactly {sorted(moved)}",
        )

    # allow_missing_arm64 leaves out absent arm64 artifacts, and says so.
    for r2_only, expected, missing in (
        ("true", R2_ARTIFACTS, "portable-linux-aarch64"),
        ("false", FULL_ARTIFACTS, " ".join(sorted(ARM64_ARTIFACTS))),
    ):
        status, calls, out = attempt(r2_only, missing, allow_missing_arm64="true")
        require(
            status == 0,
            f"{DOWNLOAD_STEP} (r2_only={r2_only}, allow_missing_arm64) failed "
            f"with only arm64 {missing} missing: {out}",
        )
        require(
            sorted(calls) == sorted(expected),
            f"{DOWNLOAD_STEP}: allow_missing_arm64 must not change what is "
            f"attempted, attempted {sorted(calls)}",
        )
        require(
            "::warning::" in out and all(name in out for name in missing.split()),
            f"{DOWNLOAD_STEP}: allow_missing_arm64 left out {missing} without "
            f"naming it in a warning: {out}",
        )

    # ...and nothing else: every other absence still fails the job.
    for r2_only, missing in (
        ("true", "macos-dmg"),
        ("true", "portable-linux-x86_64 portable-linux-aarch64"),
        ("false", "electron-windows-x64 electron-windows-arm64"),
    ):
        status, _, out = attempt(r2_only, missing, allow_missing_arm64="true")
        required = [name for name in missing.split() if name not in ARM64_ARTIFACTS]
        require(
            status != 0,
            f"{DOWNLOAD_STEP} (r2_only={r2_only}): allow_missing_arm64 let "
            f"{required} go missing",
        )
        for name in required:
            require(name in out, f"{DOWNLOAD_STEP}: missing {name} was not reported")


EXPRESSION = re.compile(r"^\$\{\{\s*(.*?)\s*\}\}$", re.DOTALL)
# Outputs of the `uses:` steps the simulation does not execute.
FAKE_ACTION_OUTPUTS = {"app-token": {"token": "fake-app-token"}}


@dataclass(frozen=True)
class Scenario:
    """The inputs and secrets of one simulated workflow dispatch."""

    r2_only: bool = False
    dry_run: bool = False
    allow_missing_arm64: bool = False
    # Space-separated artifacts the fake `gh` reports as absent.
    missing: str = ""
    unset_secrets: frozenset[str] = frozenset()
    homebrew_status: int = 0
    # Exit status of the (fake) release-ref ancestry checker.
    ancestry_status: int = 0
    # The artifact that names a fleet machine, if any.
    leaking: str = ""

    def inputs(self) -> dict[str, str]:
        return {
            "tag": SIM_TAG,
            "run_id": LINUX_RUN,
            "windows_run_id": WINDOWS_RUN,
            "dry_run": str(self.dry_run).lower(),
            "r2_only": str(self.r2_only).lower(),
            "allow_missing_arm64": str(self.allow_missing_arm64).lower(),
            "macos_run_id": "",
        }


@dataclass
class JobRun:
    """What one simulated run of the job did."""

    failed_step: str | None = None
    output: str = ""
    releases: list[str] = field(default_factory=list)
    r2_objects: set[str] = field(default_factory=set)
    homebrew_calls: list[str] = field(default_factory=list)
    ancestry_calls: list[str] = field(default_factory=list)
    downloads: list[str] = field(default_factory=list)

    def published(self) -> bool:
        return bool(self.releases or self.r2_objects or self.homebrew_calls)

    def describe(self) -> str:
        return (
            f"failed step: {self.failed_step!r}; releases: {self.releases}; "
            f"R2 objects: {sorted(self.r2_objects)}; Homebrew calls: "
            f"{self.homebrew_calls}; output tail:\n{self.output[-3000:]}"
        )


def evaluate_condition(condition: str | None, inputs: dict[str, str]) -> bool:
    """Evaluate a step `if:` built from `&&`-joined terms this workflow uses.

    Anything else is a ContractError, so a new kind of condition forces this
    simulator to learn it rather than being guessed at.
    """
    if condition is None:
        return True
    match = EXPRESSION.match(condition.strip())
    expression = match.group(1) if match else condition.strip()
    result = True
    for raw_term in expression.split("&&"):
        term = raw_term.strip()
        negated = term.startswith("!")
        operand = term.removeprefix("!").strip()
        input_match = re.fullmatch(r"inputs\.(\w+)", operand)
        if input_match and input_match.group(1) in inputs:
            result = result and ((inputs[input_match.group(1)] == "true") != negated)
        elif term == "vars.ENABLE_PUBLIC_RELEASE != 'false'":
            # An unset repository variable: the default, enabled.
            continue
        else:
            raise ContractError(f"job simulation cannot evaluate `if:` term {term!r}")
    return result


def resolve_env(
    value: str,
    scenario: Scenario,
    step_outputs: dict[str, dict[str, str]],
) -> str:
    """Resolve one `env:` value the way the runner would for `scenario`."""
    match = EXPRESSION.match(value)
    if not match:
        return value
    expression = match.group(1)
    inputs = scenario.inputs()
    if found := re.fullmatch(r"inputs\.(\w+)", expression):
        require(found.group(1) in inputs, f"unknown input in {value!r}")
        return inputs[found.group(1)]
    if found := re.fullmatch(r"secrets\.(\w+)", expression):
        name = found.group(1)
        return "" if name in scenario.unset_secrets else f"fake-{name}"
    if found := re.fullmatch(r"secrets\.(\w+) != ''", expression):
        return "false" if found.group(1) in scenario.unset_secrets else "true"
    if found := re.fullmatch(r"steps\.([\w-]+)\.outputs\.([\w-]+)", expression):
        # A skipped step's outputs are empty, as on the runner.
        return step_outputs.get(found.group(1), {}).get(found.group(2), "")
    if found := re.fullmatch(r"vars\.\w+ \|\| '([^']*)'", expression):
        return found.group(1)
    raise ContractError(f"job simulation cannot resolve env value {value!r}")


def install_executable(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8", newline="\n")
    path.chmod(0o755)


def simulate_job(text: str, scenario: Scenario) -> JobRun:
    """Run the job's steps in order, as the runner would for `scenario`.

    Each step runs only if its `if:` holds, with its own resolved `env:`, and
    the first failing step ends the job. `uses:` steps are not executed: the
    checkout is the prepared workspace, and nix and the App token are faked.
    The Cloudflare R2 upload scripts are the repository's real ones.
    """
    steps = steps_of(load(text))
    run = JobRun()
    with tempfile.TemporaryDirectory(prefix="publish-release-job-") as tmp:
        cwd = Path(tmp)
        workspace = cwd / "workspace"
        bin_dir = cwd / "bin"
        for name, content in (("gh", FAKE_GH), ("nix", FAKE_NIX), ("rclone", FAKE_RCLONE)):
            install_executable(bin_dir / name, content)
        install_executable(cwd / "nixpkgs" / "just" / "just", FAKE_JUST)
        install_executable(cwd / "nixpkgs" / "_7zz" / "7zz", FAKE_7ZZ)
        for script in (*R2_SCRIPTS, *FLEET_NAMES_FILES):
            install_executable(
                workspace / script, (ROOT / script).read_text(encoding="utf-8")
            )
        install_executable(workspace / HOMEBREW_SCRIPT, FAKE_HOMEBREW)
        install_executable(workspace / ANCESTRY_SCRIPT, FAKE_ANCESTRY)
        # The real submodule normalisation, in a real (submodule-less) git
        # checkout, as the job runs it after actions/checkout.
        install_executable(
            workspace / NORMALISE_SCRIPT, (ROOT / NORMALISE_SCRIPT).read_text(encoding="utf-8")
        )
        subprocess.run(
            ["git", "init", "--quiet", str(workspace)],
            env={**os.environ, "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"},
            capture_output=True,
            text=True,
            timeout=60,
            check=True,
        )
        (cwd / "runner-temp").mkdir()
        logs = {
            name: cwd / f"{name}.log"
            for name in ("downloads", "releases", "rclone", "homebrew", "ancestry", "output")
        }
        for log in logs.values():
            log.write_text("", encoding="utf-8")
        base_env = {
            "PATH": f"{bin_dir}{os.pathsep}{os.environ.get('PATH', '')}",
            "CI": "true",
            "RUNNER_TEMP": str(cwd / "runner-temp"),
            "GITHUB_OUTPUT": str(logs["output"]),
            "FAKE_GH_LOG": str(logs["downloads"]),
            "FAKE_GH_RELEASES": str(logs["releases"]),
            "FAKE_GH_FILES": "\n".join(f"{k} {v}" for k, v in ARTIFACT_FILES.items()),
            "FAKE_GH_MISSING": scenario.missing,
            "FAKE_NIX_PACKAGES": str(cwd / "nixpkgs"),
            "FAKE_GH_LEAKING": scenario.leaking,
            "FAKE_GH_LEAK": FAKE_FLEET_NAME,
            "FAKE_RCLONE_LOG": str(logs["rclone"]),
            "FAKE_HOMEBREW_LOG": str(logs["homebrew"]),
            "FAKE_HOMEBREW_STATUS": str(scenario.homebrew_status),
            "FAKE_GH_HEAD_SHA": FAKE_HEAD_SHA,
            "FAKE_ANCESTRY_LOG": str(logs["ancestry"]),
            "FAKE_ANCESTRY_STATUS": str(scenario.ancestry_status),
        }

        step_outputs: dict[str, dict[str, str]] = {}
        for index, step in enumerate(steps):
            label = step_label(index, step)
            if not evaluate_condition(step.get("if"), scenario.inputs()):
                continue
            step_id = step.get("id")
            if "run" not in step:
                if step_id:
                    step_outputs[step_id] = FAKE_ACTION_OUTPUTS.get(step_id, {})
                continue
            env = {
                key: resolve_env(value, scenario, step_outputs)
                for key, value in (step.get("env") or {}).items()
            }
            logs["output"].write_text("", encoding="utf-8")
            result = run_script(step["run"], {**base_env, **env}, workspace)
            run.output += f"--- {label} (exit {result.returncode})\n{result.stdout}{result.stderr}"
            if result.returncode != 0:
                run.failed_step = label
                break
            if step_id:
                step_outputs[step_id] = dict(
                    line.split("=", 1)
                    for line in logs["output"].read_text(encoding="utf-8").splitlines()
                    if "=" in line
                )

        run.releases = logs["releases"].read_text(encoding="utf-8").splitlines()
        run.r2_objects = set(logs["rclone"].read_text(encoding="utf-8").splitlines())
        run.homebrew_calls = logs["homebrew"].read_text(encoding="utf-8").splitlines()
        run.ancestry_calls = logs["ancestry"].read_text(encoding="utf-8").splitlines()
        run.downloads = logs["downloads"].read_text(encoding="utf-8").splitlines()
    return run


# Scenarios in which the Homebrew credential is absent. r2_only and dry_run
# never need it, so they are simulated without it.
NO_HOMEBREW_KEY = frozenset({HOMEBREW_SECRET})


def check_full_publish(text: str) -> None:
    full = simulate_job(text, Scenario())
    require(full.failed_step is None, f"full publish failed: {full.describe()}")
    require(
        sorted(full.releases) == sorted(EXPECTED_RELEASES),
        f"full publish must create both GitHub releases: {full.describe()}",
    )
    require(
        full.r2_objects == EXPECTED_R2_OBJECTS,
        f"full publish must write every R2 object: {full.describe()}",
    )
    require(
        len(full.homebrew_calls) == 1,
        f"full publish must stage the Homebrew tap once: {full.describe()}",
    )
    # One check, of the Linux/macOS run's and the Windows run's commits (the
    # simulated dispatch has no separate macOS run).
    require(
        full.ancestry_calls == [f"--require-clean {FAKE_HEAD_SHA} {FAKE_HEAD_SHA}"],
        f"full publish must check the ancestry of every published run: "
        f"{full.ancestry_calls}; {full.describe()}",
    )


def check_ancestry_failure_publishes_nothing(text: str) -> None:
    for scenario in (Scenario(ancestry_status=1), Scenario(ancestry_status=1, r2_only=True)):
        refused = simulate_job(text, scenario)
        require(
            refused.failed_step == ANCESTRY_STEP
            and not refused.published()
            and not refused.downloads,
            f"a commit on no release ref must stop the job at {ANCESTRY_STEP!r} "
            f"before anything is downloaded or published: {refused.describe()}",
        )


def check_fleet_name_publishes_nothing(text: str) -> None:
    for scenario in (
        Scenario(leaking="macos-dmg"),
        Scenario(leaking="macos-dmg", r2_only=True, unset_secrets=NO_HOMEBREW_KEY),
    ):
        refused = simulate_job(text, scenario)
        require(
            refused.failed_step == FLEET_NAMES_STEP
            and not refused.published()
            and f": {FAKE_FLEET_NAME} " in refused.output,
            f"an artifact that names a fleet machine must stop the job at "
            f"{FLEET_NAMES_STEP!r} before anything is published: {refused.describe()}",
        )


def check_r2_only(text: str) -> None:
    r2 = simulate_job(text, Scenario(r2_only=True, unset_secrets=NO_HOMEBREW_KEY))
    require(
        r2.failed_step is None,
        f"r2_only publish failed; every step it runs needs its inputs "
        f"downloaded in r2_only mode: {r2.describe()}",
    )
    require(
        r2.r2_objects == EXPECTED_R2_OBJECTS,
        f"r2_only must be a complete R2 publish (Linux portable AND macOS), "
        f"or R2's `latest` aliases disagree: {r2.describe()}",
    )
    require(
        not r2.releases and not r2.homebrew_calls,
        f"r2_only must not touch GitHub releases or Homebrew: {r2.describe()}",
    )


def check_r2_only_without_arm64(text: str) -> None:
    # The arm64 Linux build fails in every run so far, so this is the r2_only
    # publish a Linux x86_64 + macOS release actually gets.
    r2 = simulate_job(
        text,
        Scenario(
            r2_only=True,
            allow_missing_arm64=True,
            missing="portable-linux-aarch64",
            unset_secrets=NO_HOMEBREW_KEY,
        ),
    )
    require(
        r2.failed_step is None,
        f"r2_only with allow_missing_arm64 failed without the aarch64 "
        f"tarball: {r2.describe()}",
    )
    expected = {obj for obj in EXPECTED_R2_OBJECTS if "aarch64" not in obj}
    require(
        r2.r2_objects == expected,
        f"r2_only with allow_missing_arm64 must publish every R2 object but "
        f"the aarch64 ones: {r2.describe()}",
    )
    require(
        not r2.releases and not r2.homebrew_calls,
        f"r2_only must not touch GitHub releases or Homebrew: {r2.describe()}",
    )


def check_dry_run(text: str) -> None:
    dry = simulate_job(text, Scenario(dry_run=True, unset_secrets=NO_HOMEBREW_KEY))
    require(dry.failed_step is None, f"dry run failed: {dry.describe()}")
    require(not dry.published(), f"dry run must publish nothing: {dry.describe()}")


def check_homebrew_failure_fails_job(text: str) -> None:
    failing = simulate_job(text, Scenario(homebrew_status=1))
    require(
        failing.failed_step == HOMEBREW_STEP,
        f"a Homebrew staging failure must fail the job at {HOMEBREW_STEP!r}: "
        f"{failing.describe()}",
    )


def check_homebrew_key_required_up_front(text: str) -> None:
    keyless = simulate_job(text, Scenario(unset_secrets=NO_HOMEBREW_KEY))
    require(
        keyless.failed_step is not None and not keyless.published(),
        f"a full publish without {HOMEBREW_SECRET} must fail before anything "
        f"is published: {keyless.describe()}",
    )


JOB_CHECKS: tuple[Callable[[str], None], ...] = (
    check_full_publish,
    check_ancestry_failure_publishes_nothing,
    check_fleet_name_publishes_nothing,
    check_r2_only,
    check_r2_only_without_arm64,
    check_dry_run,
    check_homebrew_failure_fails_job,
    check_homebrew_key_required_up_front,
)


def check_job_runs(text: str) -> None:
    """Every mode is internally consistent and publishes exactly its targets.

    Each check simulates its own job run in its own directories; they are
    subprocess-bound, so they run concurrently.
    """
    with ThreadPoolExecutor(max_workers=len(JOB_CHECKS)) as pool:
        for future in [pool.submit(check, text) for check in JOB_CHECKS]:
            future.result()


def validate(text: str) -> None:
    validate_static(text)
    check_validation_step(text)
    check_download_step(text)
    check_job_runs(text)


def mutation_suite(text: str) -> int:
    """Prove the contract rejects each regression it exists to catch."""

    def mutate(old: str, new: str, *more: str) -> str:
        """Apply one or more (old, new) replacements, each at its first match."""
        mutated = text
        pairs = [(old, new), *zip(more[::2], more[1::2])]
        for source, replacement in pairs:
            require(source in mutated, f"mutation source missing: {source!r}")
            mutated = mutated.replace(source, replacement, 1)
        return mutated

    homebrew_staging = (
        "          if ! ./scripts/stage-homebrew-tap-release-assets.sh \\\n"
        '            --version "${TAG}" \\\n'
        "            --tarball-dir dist \\\n"
        "            --dmg-dir dist; then\n"
    )
    homebrew_error_exit = "the cause is fixed.\"\n            exit 1\n"
    homebrew_check_exit = "re-run with r2_only or dry_run.\"\n            exit 1\n"

    def step_if(step: str, condition: str) -> str:
        return f"      - name: {step}\n        if: ${{{{ {condition} }}}}\n"

    linux_r2 = "Upload Linux portable tarballs to Cloudflare R2"
    macos_r2 = "Upload macOS artifacts to Cloudflare R2"
    # The pre-fix Homebrew step: a staging failure became a notice.
    homebrew_swallowed = mutate(
        homebrew_staging,
        "          ./scripts/stage-homebrew-tap-release-assets.sh \\\n"
        '            --version "${TAG}" \\\n'
        "            --tarball-dir dist \\\n"
        '            --dmg-dir dist || echo "Homebrew staging completed with notice."\n'
        "          if false; then\n",
    )

    # Each checked by the ONE simulated job run that must catch it, so the
    # simulation itself (not only a static pin or the download-set pin) is
    # shown to catch every one.
    job_run_mutations: dict[str, tuple[str, Callable[[str], None]]] = {
        # The daed04089 regression: r2_only downloads only the Linux tarballs
        # while the macOS R2 upload it also runs exits 1 on an empty dist/.
        "r2-only-omits-macos-artifacts": (
            mutate(
                "            portable-linux-aarch64\n            macos-cli-tarball\n"
                "            macos-dmg\n          )\n",
                "            portable-linux-aarch64\n          )\n",
                "            install-script\n",
                "            macos-cli-tarball\n            macos-dmg\n            install-script\n",
            ),
            check_r2_only,
        ),
        # The other half-fix: skip the macOS upload in r2_only, so R2's
        # macos/latest stays on the previous release while linux/latest moves.
        "r2-only-skips-macos-r2-upload": (
            mutate(
                step_if(macos_r2, "!inputs.dry_run"),
                step_if(macos_r2, "!inputs.dry_run && !inputs.r2_only"),
            ),
            check_r2_only,
        ),
        "r2-only-skips-linux-r2-upload": (
            mutate(
                step_if(linux_r2, "!inputs.dry_run"),
                step_if(linux_r2, "!inputs.dry_run && !inputs.r2_only"),
            ),
            check_r2_only,
        ),
        "r2-only-creates-github-release": (
            mutate(
                step_if(PRIVATE_RELEASE_STEP, "!inputs.dry_run && !inputs.r2_only"),
                step_if(PRIVATE_RELEASE_STEP, "!inputs.dry_run"),
            ),
            check_r2_only,
        ),
        "r2-only-stages-homebrew": (
            mutate(
                step_if(HOMEBREW_STEP, "!inputs.dry_run && !inputs.r2_only"),
                step_if(HOMEBREW_STEP, "!inputs.dry_run"),
            ),
            check_r2_only,
        ),
        "full-publish-skips-homebrew": (
            mutate(
                step_if(HOMEBREW_STEP, "!inputs.dry_run && !inputs.r2_only"),
                step_if(HOMEBREW_STEP, "!inputs.dry_run && inputs.r2_only"),
            ),
            check_full_publish,
        ),
        "dry-run-uploads-to-r2": (
            mutate(step_if(linux_r2, "!inputs.dry_run"), f"      - name: {linux_r2}\n"),
            check_dry_run,
        ),
        "fleet-name-scan-removed": (
            mutate(f"      - name: {FLEET_NAMES_STEP}\n        run: nix shell", "      - run: true || nix shell"),
            check_fleet_name_publishes_nothing,
        ),
        **{
            f"fleet-name-scan-without-{package}": (
                mutate(f" nixpkgs#{package} ", " "),
                check_full_publish,
            )
            for package in ("python3", "just", "_7zz", "libarchive", "zstd")
        },
        "fleet-name-scan-only-in-full-publish": (
            mutate(
                f"      - name: {FLEET_NAMES_STEP}\n",
                step_if(FLEET_NAMES_STEP, "!inputs.r2_only"),
            ),
            check_fleet_name_publishes_nothing,
        ),
        "homebrew-failure-swallowed": (homebrew_swallowed, check_homebrew_failure_fails_job),
        # DBISO-M1: the ancestry check must gate the publish.
        "ancestry-check-skipped": (
            mutate(
                f'          env -u GH_TOKEN {ANCESTRY_SCRIPT} --require-clean "${{commits[@]}}"\n',
                f'          env -u GH_TOKEN {ANCESTRY_SCRIPT} --require-clean "${{commits[@]}}" || true\n',
            ),
            check_ancestry_failure_publishes_nothing,
        ),
        "ancestry-check-gets-job-token": (
            mutate(f"          env -u GH_TOKEN {ANCESTRY_SCRIPT}", f"          {ANCESTRY_SCRIPT}"),
            check_full_publish,
        ),
        "ancestry-check-skips-windows-run": (
            mutate(
                'for run_id in "${RUN_ID}" "${MACOS_RUN_ID}" "${WINDOWS_RUN_ID}"; do',
                'for run_id in "${RUN_ID}" "${MACOS_RUN_ID}"; do',
            ),
            check_full_publish,
        ),
        "homebrew-failure-only-warns": (
            mutate(homebrew_error_exit, "the cause is fixed.\"\n            exit 0\n"),
            check_homebrew_failure_fails_job,
        ),
        # The pre-fix credential handling: a missing key skipped Homebrew.
        "homebrew-missing-key-skips": (
            mutate(
                homebrew_check_exit,
                "re-run with r2_only or dry_run.\"\n            exit 0\n",
            ),
            check_homebrew_key_required_up_front,
        ),
    }

    job_permissions = "    permissions:\n"
    mutations: dict[str, str | tuple[str, Callable[[str], None]]] = {
        **job_run_mutations,
        # The static no-op ban catches the pre-fix `|| echo` on its own, too.
        "homebrew-failure-swallowed-static": (homebrew_swallowed, validate_static),
        "checkout-persists-token": mutate("          persist-credentials: false\n", ""),
        "checkout-shallow": mutate("          fetch-depth: 0\n", ""),
        "ancestry-check-removed": mutate(
            f'          env -u GH_TOKEN {ANCESTRY_SCRIPT} --require-clean "${{commits[@]}}"\n',
            "          :\n",
        ),
        "normalisation-step-removed": mutate(
            f"      - name: {NORMALISE_STEP}\n        run: {NORMALISE_SCRIPT}\n\n", ""
        ),
        "normalisation-only-in-full-publish": mutate(
            f"      - name: {NORMALISE_STEP}\n",
            f"      - name: {NORMALISE_STEP}\n        if: ${{{{ !inputs.r2_only }}}}\n",
        ),
        "ancestry-check-only-in-full-publish": mutate(
            f"      - name: {ANCESTRY_STEP}\n",
            f"      - name: {ANCESTRY_STEP}\n        if: ${{{{ !inputs.r2_only }}}}\n",
        ),
        "checkout-persist-true": mutate(
            "persist-credentials: false", "persist-credentials: true"
        ),
        "workflow-permissions-default": mutate("permissions: {}\n", ""),
        "job-permissions-widened": mutate(
            "      actions: read\n", "      actions: read\n      pull-requests: write\n"
        ),
        "job-level-token-env": mutate(
            "    permissions:\n",
            "    env:\n      GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n    permissions:\n",
        ),
        "r2-step-gets-job-token": mutate(
            "          R2_ACCESS_KEY_ID: ${{ secrets.R2_ACCESS_KEY_ID }}\n",
            "          R2_ACCESS_KEY_ID: ${{ secrets.R2_ACCESS_KEY_ID }}\n"
            "          GH_TOKEN: ${{ github.token }}\n",
        ),
        "homebrew-step-gets-app-token": mutate(
            "          HOMEBREW_TAP_SSH_KEY: ${{ secrets.HOMEBREW_TAP_SSH_KEY }}\n",
            "          HOMEBREW_TAP_SSH_KEY: ${{ secrets.HOMEBREW_TAP_SSH_KEY }}\n"
            "          GH_TOKEN: ${{ steps.app-token.outputs.token }}\n",
        ),
        "tag-interpolated-into-run": mutate(
            '            --version "${TAG}" \\\n',
            '            --version "${{ inputs.tag }}" \\\n',
        ),
        "public-repo-var-interpolated-into-run": mutate(
            '          echo "Publishing release ${TAG} to ${PUBLIC_REPO}..."\n',
            '          PUBLIC_REPO="${{ vars.PUBLIC_RELEASE_REPO }}"\n'
            '          echo "Publishing release ${TAG} to ${PUBLIC_REPO}..."\n',
        ),
        "app-token-installation-wide": mutate(
            "          repositories: ${{ steps.inputs.outputs.public-repo-name }}\n", ""
        ),
        "app-token-all-permissions": mutate("          permission-contents: write\n", ""),
        "app-token-extra-permission": mutate(
            "          permission-contents: write\n",
            "          permission-contents: write\n          permission-issues: write\n",
        ),
        "app-token-fixed-owner": mutate(
            "          owner: ${{ steps.inputs.outputs.public-repo-owner }}\n",
            "          owner: agent-harbor\n",
        ),
        "validation-not-first": mutate(
            "      - name: Validate inputs\n        id: inputs\n",
            "      - name: Validate inputs later\n        id: inputs\n",
        ),
        "validation-never-fails": mutate('          exit "${status}"\n', "          exit 0\n"),
        "validation-accepts-any-tag": mutate(
            "          tag_re='^v(0|", "          tag_re='^v.*$|^v(0|"
        ),
        "download-swallows-failure": mutate(
            "--dir dist; then\n", "--dir dist || true; then\n"
        ),
        "download-forgets-missing": mutate(
            '                missing+=("${name} (run ${run_id})")\n', "                :\n"
        ),
        "arm64-allowance-unconditional": mutate(
            '"${ALLOW_MISSING_ARM64}" == "true" && ', ""
        ),
        "arm64-allowance-covers-everything": mutate(
            ' && "${arm64_artifacts}" == *" ${name} "*', ""
        ),
        "arm64-allowance-silent": mutate(
            '            echo "::warning::publishing without', '            : "::notice::publishing without'
        ),
        "arm64-allowance-drops-macos": (
            mutate(
                'arm64_artifacts=" portable-linux-aarch64',
                'arm64_artifacts=" macos-dmg portable-linux-aarch64',
            ),
            check_download_step,
        ),
        "download-drops-expected-artifact": mutate("            macos-dmg\n", ""),
        "download-macos-from-linux-run": mutate(
            'echo "${MACOS_RUN_ID:-${RUN_ID}}"', 'echo "${RUN_ID}"'
        ),
        "download-everything-from-macos-run": mutate(
            '              *) echo "${RUN_ID}" ;;', '              *) echo "${MACOS_RUN_ID:-${RUN_ID}}" ;;'
        ),
        "validation-accepts-any-macos-run": mutate(
            '"${MACOS_RUN_ID}" =~ ${run_id_re}', '"${MACOS_RUN_ID}" =~ .*'
        ),
        "download-windows-from-linux-run": mutate(
            'download "${WINDOWS_RUN_ID}" "${name}"', 'download "${RUN_ID}" "${name}"'
        ),
    }
    def accepted(item: tuple[str, str | tuple[str, Callable[[str], None]]]) -> str | None:
        name, mutation = item
        mutated, check = mutation if isinstance(mutation, tuple) else (mutation, validate)
        try:
            check(mutated)
        except ContractError:
            return None
        return name

    # Each check runs in its own temporary directories, and the work is
    # subprocess-bound, so the mutations run concurrently.
    with ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 1)) as pool:
        survivors = [name for name in pool.map(accepted, mutations.items()) if name]
    require(not survivors, f"negative mutation(s) were accepted: {survivors}")
    return len(mutations)


def main() -> int:
    text = WORKFLOW.read_text(encoding="utf-8")
    validate(text)
    rejected = mutation_suite(text)
    print(
        f"publish-release.yml: least-privilege tokens, env-only inputs, a "
        f"fail-closed artifact set, consistent r2_only/dry_run modes and a "
        f"required Homebrew update hold; {rejected} negative mutations rejected"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        sys.exit(1)
