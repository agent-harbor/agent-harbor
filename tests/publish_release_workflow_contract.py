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
* only the two GitHub API steps receive the job token, and only the public
  upload step receives the App token, each through its own step `env:`;
* the App token is scoped to the one public repository and to
  `contents: write` (https://github.com/actions/create-github-app-token#inputs);
* every expected artifact must download. The download step is executed
  against a fake `gh` to prove the exact artifact set per mode, and that a
  missing artifact fails the job after all others were attempted.

Each invariant is also proven to be enforced: `mutation_suite` applies a
regression to the real workflow text and requires the contract to reject it.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from typing import Any

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "publish-release.yml"

JOB = "publish"
JOB_PERMISSIONS = {"contents": "write", "actions": "read"}

VALIDATE_STEP = "Validate inputs"
DOWNLOAD_STEP = "Download release artifacts"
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
R2_ARTIFACTS = [
    (LINUX_RUN, "portable-linux-x86_64"),
    (LINUX_RUN, "portable-linux-aarch64"),
]
FULL_ARTIFACTS = R2_ARTIFACTS + [
    (LINUX_RUN, "static-linux-x86_64"),
    (LINUX_RUN, "linux-packages"),
    (LINUX_RUN, "electron-linux-x64"),
    (LINUX_RUN, "electron-linux-arm64"),
    (LINUX_RUN, "macos-dmg"),
    (LINUX_RUN, "macos-cli-tarball"),
    (LINUX_RUN, "install-script"),
    (WINDOWS_RUN, "electron-windows-x64"),
    (WINDOWS_RUN, "electron-windows-arm64"),
]

VALID_INPUTS = {
    "TAG": "v0.6.1",
    "RUN_ID": "35569817305",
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
    {"WINDOWS_RUN_ID": "1 2"},
    {"PUBLIC_REPO": ""},
    {"PUBLIC_REPO": "agent-harbor"},
    {"PUBLIC_REPO": "agent-harbor/a/b"},
    {"PUBLIC_REPO": "agent-harbor/.."},
    {"PUBLIC_REPO": "-x/agent-harbor-public"},
    {"PUBLIC_REPO": "agent-harbor/agent harbor"},
]
VALID_TAGS = ["v0.6.1", "v10.20.30", "v0.3.20-rc.1", "v1.0.0-beta-2.x"]

# The shell GitHub Actions runs an unspecified `run:` with, plus pipefail as
# with `shell: bash`: https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstepsshell
BASH = ["bash", "--noprofile", "--norc", "-eo", "pipefail"]

# Records every `gh run download` and materialises a file for the artifact,
# unless it is listed in FAKE_GH_MISSING (then it fails like a missing one).
FAKE_GH = """#!/usr/bin/env bash
set -euo pipefail
if [[ "$1 $2" != "run download" ]]; then
  echo "fake gh: unexpected command: $*" >&2
  exit 97
fi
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
mkdir -p "$dir"
printf '%s\\n' "$name" >"$dir/$name.bin"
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
        require(
            "|| true" not in run,
            f"{label}: `|| true` would let a release ship with a silent failure",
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

    job_token_steps = referencing_steps(steps, JOB_TOKEN_REFERENCES)
    require(
        job_token_steps == {DOWNLOAD_STEP, PRIVATE_RELEASE_STEP},
        f"only {DOWNLOAD_STEP!r} and {PRIVATE_RELEASE_STEP!r} may receive the "
        f"job token, found {sorted(job_token_steps)}",
    )
    app_token_steps = referencing_steps(steps, (APP_TOKEN_REFERENCE,))
    require(
        app_token_steps == {PUBLIC_RELEASE_STEP},
        f"only {PUBLIC_RELEASE_STEP!r} may receive the App token, "
        f"found {sorted(app_token_steps)}",
    )
    for name in (DOWNLOAD_STEP, PRIVATE_RELEASE_STEP, PUBLIC_RELEASE_STEP):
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

    def attempt(r2_only: str, missing: str = "") -> tuple[int, list[tuple[str, str]], str]:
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
                    "RUN_ID": LINUX_RUN,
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


def validate(text: str) -> None:
    validate_static(text)
    check_validation_step(text)
    check_download_step(text)


def mutation_suite(text: str) -> int:
    """Prove the contract rejects each regression it exists to catch."""

    def mutate(old: str, new: str) -> str:
        require(old in text, f"mutation source missing: {old!r}")
        return text.replace(old, new, 1)

    job_permissions = "    permissions:\n"
    mutations = {
        "checkout-persists-token": mutate("          persist-credentials: false\n", ""),
        "checkout-persist-true": mutate(
            "persist-credentials: false", "persist-credentials: true"
        ),
        "workflow-permissions-default": mutate("permissions: {}\n", ""),
        "job-permissions-widened": mutate(
            "      actions: read\n", "      actions: read\n      pull-requests: write\n"
        ),
        "job-level-token-env": mutate(
            "    timeout-minutes: 120\n",
            "    timeout-minutes: 120\n"
            "    env:\n      GH_TOKEN: ${{ secrets.GITHUB_TOKEN }}\n",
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
            '              missing+=("${name} (run ${run_id})")\n', "              :\n"
        ),
        "download-drops-expected-artifact": mutate("            macos-dmg\n", ""),
        "download-windows-from-linux-run": mutate(
            'download "${WINDOWS_RUN_ID}" "${name}"', 'download "${RUN_ID}" "${name}"'
        ),
    }
    for name, mutated in mutations.items():
        try:
            validate(mutated)
        except ContractError:
            continue
        raise ContractError(f"negative mutation was accepted: {name}")
    return len(mutations)


def main() -> int:
    text = WORKFLOW.read_text(encoding="utf-8")
    validate(text)
    rejected = mutation_suite(text)
    print(
        f"publish-release.yml: least-privilege tokens, env-only inputs and a "
        f"fail-closed artifact set hold; {rejected} negative mutations rejected"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        sys.exit(1)
