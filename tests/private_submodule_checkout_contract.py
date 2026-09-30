#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Every workflow job that installs JS dependencies checks out `platform`.

yarn.lock lists the private `platform` submodule as a workspace, and Yarn
turns on immutable installs whenever `CI` is set
(https://yarnpkg.com/configuration/yarnrc#enableImmutableInstalls). A job that
runs `yarn` without the submodule therefore stops with YN0028 ("The lockfile
would have been modified by this install"). On the persistent self-hosted
runners this stayed hidden for a long time: a stale `platform` left behind by
an earlier recursive checkout, at whatever revision that job had, satisfied
the install. Fresh runners failed.

The default GITHUB_TOKEN cannot clone a sibling private repository, so each
such job mints a short-lived CI Token Provider App installation token
(https://github.com/actions/create-github-app-token) and hands it only to
`actions/checkout`. This contract pins that shape across ALL workflow files,
because YAML anchors, which keep it in one place inside ci.yml, cannot be
shared between files:

* a job that runs `yarn`, unless it deliberately installs without the
  submodule (`YARN_ENABLE_IMMUTABLE_INSTALLS=false`), checks out with
  `submodules: recursive` and a token minted earlier in the same job;
* that token is read-only, scoped to exactly the repositories the recursive
  checkout reads, and not persisted into the working tree
  (`persist-credentials: false`), where later, PR-controlled steps could
  read it;
* a job that delegates to a reusable workflow in another repository passes
  explicit secrets, never `secrets: inherit`, which would hand every
  repository and organization secret to code this repository does not
  control.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path
from typing import Any

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = ROOT / ".github" / "workflows"

TOKEN_ACTION = "actions/create-github-app-token@"
CHECKOUT_ACTION = "actions/checkout@"
SUBMODULE_REPOSITORIES = ["agent-harbor", "agent-harbor-public", "platform"]
DISABLED_IF = "${{ false }}"
IMMUTABLE_OFF = "YARN_ENABLE_IMMUTABLE_INSTALLS=false"
# `yarn` as a command word, not as part of a path or another identifier.
YARN_COMMAND = re.compile(r"(?:^|[\s;&|(])yarn(?:\s|$)", re.MULTILINE)

# Jobs that do check out the submodules, but with a token that is neither
# scoped to SUBMODULE_REPOSITORIES nor read-only, and persist it. They predate
# this contract. Tightening them is a separate, reviewed change to the release
# pipeline; until then each is listed so that no NEW job can copy the shape.
# An entry that no longer needs the exception fails the contract, so the list
# can only shrink.
LEGACY_UNSCOPED_TOKEN_JOBS = {
    ("release.yml", "build-linux"),
    ("release.yml", "build-electron-linux-x64"),
    ("release.yml", "build-electron-linux-arm64"),
    ("release.yml", "build-macos"),
}

# The shared lint workflow mints its own submodule token from the App pair.
SHARED_LINT_WORKFLOW = "metacraft-labs/devops-modules/.github/workflows/reusable-lint.yml@"
SHARED_LINT_SECRETS = {
    "CI_TOKEN_PROVIDER_APP_ID": "${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}",
    "CI_TOKEN_PROVIDER_PRIVATE_KEY": "${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}",
}

# A caller of the shared lint workflow in the shape the contract requires;
# the mutation suite breaks it one way at a time.
LINT_CALLER_SECRETS = (
    "    secrets:\n"
    "      CI_TOKEN_PROVIDER_APP_ID: ${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}\n"
    "      CI_TOKEN_PROVIDER_PRIVATE_KEY: ${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}\n"
)
LINT_CALLER = (
    "on: workflow_dispatch\n"
    "jobs:\n"
    "  lint:\n"
    f"    uses: {SHARED_LINT_WORKFLOW}dev\n"
    + LINT_CALLER_SECRETS
    + "    permissions:\n"
    "      contents: read\n"
)


class ContractError(Exception):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def token_reference(step_id: str) -> str:
    return "${{ steps." + step_id + ".outputs.token }}"


def check_submodule_job(where: str, steps: list[dict[str, Any]], legacy: bool) -> None:
    """Require an App-token recursive checkout; strict unless `legacy`."""

    checkouts = [
        (index, step)
        for index, step in enumerate(steps)
        if str(step.get("uses", "")).startswith(CHECKOUT_ACTION)
    ]
    require(checkouts, f"{where}: runs yarn but never checks out the repository")
    for index, checkout in checkouts:
        options = checkout.get("with") or {}
        require(
            options.get("submodules") == "recursive",
            f"{where}: runs yarn, so its checkout needs `submodules: recursive` "
            "(yarn.lock lists the private `platform` workspace)",
        )
        token_steps = {
            str(step.get("id")): step
            for step in steps[:index]
            if str(step.get("uses", "")).startswith(TOKEN_ACTION)
        }
        matching = [
            step
            for step_id, step in token_steps.items()
            if options.get("token") == token_reference(step_id)
        ]
        require(
            len(matching) == 1,
            f"{where}: the recursive checkout must use a CI Token Provider App "
            "token minted earlier in the same job",
        )
        if legacy:
            continue
        token_options = matching[0].get("with") or {}
        require(
            str(token_options.get("repositories", "")).split()
            == SUBMODULE_REPOSITORIES,
            f"{where}: the submodule token must be scoped to exactly "
            f"{SUBMODULE_REPOSITORIES}",
        )
        require(
            token_options.get("permission-contents") == "read"
            and not any(
                key.startswith("permission-") and key != "permission-contents"
                for key in token_options
            ),
            f"{where}: the submodule token must be read-only (contents: read)",
        )
        require(
            options.get("persist-credentials") == "false",
            f"{where}: the checkout must not persist the submodule token "
            "(`persist-credentials: false`)",
        )


def validate(workflows: dict[str, str]) -> dict[str, int]:
    """Validate every workflow; return counts for the success summary."""

    counts = {"yarn_jobs": 0, "absent_leg_jobs": 0, "disabled_jobs": 0}
    legacy_seen: set[tuple[str, str]] = set()
    for name, text in sorted(workflows.items()):
        try:
            workflow = yaml.load(text, Loader=yaml.BaseLoader)
        except yaml.YAMLError as error:
            raise ContractError(f"{name}: invalid YAML: {error}") from error
        require(isinstance(workflow, dict), f"{name}: workflow must be a mapping")
        for job_name, job in (workflow.get("jobs") or {}).items():
            where = f"{name}/{job_name}"
            uses = str(job.get("uses", ""))
            if uses and not uses.startswith("./"):
                require(
                    isinstance(job.get("secrets"), dict)
                    or "secrets" not in job,
                    f"{where}: never pass `secrets: inherit` to a reusable "
                    "workflow in another repository",
                )
                if uses.startswith(SHARED_LINT_WORKFLOW):
                    require(
                        job.get("secrets") == SHARED_LINT_SECRETS,
                        f"{where}: the shared lint workflow gets exactly the "
                        "CI Token Provider App pair it mints its submodule "
                        "token from",
                    )
                continue
            steps = job.get("steps") or []
            if not any(YARN_COMMAND.search(str(s.get("run", ""))) for s in steps):
                continue
            if job.get("if") == DISABLED_IF:
                # Cannot run. Re-enabling it re-subjects it to this contract.
                counts["disabled_jobs"] += 1
                continue
            if any(IMMUTABLE_OFF in str(s.get("run", "")) for s in steps):
                # Deliberately installs WITHOUT the submodule (the OSS build).
                counts["absent_leg_jobs"] += 1
                continue
            legacy = (name, job_name) in LEGACY_UNSCOPED_TOKEN_JOBS
            if legacy:
                legacy_seen.add((name, job_name))
            check_submodule_job(where, steps, legacy)
            counts["yarn_jobs"] += 1
    stale = LEGACY_UNSCOPED_TOKEN_JOBS - legacy_seen
    require(
        not stale,
        f"remove these from LEGACY_UNSCOPED_TOKEN_JOBS: {sorted(stale)}",
    )
    return counts


def mutation_suite(workflows: dict[str, str]) -> int:
    """Prove the contract rejects each regression it exists to catch."""

    def mutate(name: str, old: str, new: str) -> dict[str, str]:
        text = workflows[name]
        require(old in text, f"mutation source missing in {name}: {old!r}")
        return {**workflows, name: text.replace(old, new, 1)}

    # No workflow here calls the shared lint workflow any more (the
    # agents-branch lint caller was removed: `agents` runs no CI), so the
    # secrets rule for its callers is driven on a synthetic caller, shaped
    # exactly as that one was.  The positive control proves the caller is
    # accepted as written, so each negative arm fails for its own reason.
    def with_lint_caller(old: str, new: str) -> dict[str, str]:
        require(old in LINT_CALLER, f"mutation source missing in the lint caller: {old!r}")
        return {**workflows, "zz-shared-lint.yml": LINT_CALLER.replace(old, new, 1)}

    validate({**workflows, "zz-shared-lint.yml": LINT_CALLER})

    token = (
        "      - name: Generate token for internal submodules\n"
        "        id: submodule-token\n"
    )
    mutations = {
        "deploy-checkout-without-submodules": mutate(
            "reusable-deploy-site.yml", "          submodules: recursive\n", ""
        ),
        "vscode-token-persisted": mutate(
            "vscode-extension-publish.yml",
            "          persist-credentials: false\n",
            "",
        ),
        "vscode-token-writable": mutate(
            "vscode-extension-publish.yml",
            "          permission-contents: read\n",
            "          permission-contents: write\n",
        ),
        "vscode-token-installation-wide": mutate(
            "vscode-extension-publish.yml",
            "          repositories: |\n"
            "            agent-harbor\n"
            "            agent-harbor-public\n"
            "            platform\n",
            "",
        ),
        "vscode-token-extra-permission": mutate(
            "vscode-extension-publish.yml",
            "          permission-contents: read\n",
            "          permission-contents: read\n"
            "          permission-pull-requests: write\n",
        ),
        "vscode-default-token-checkout": mutate(
            "vscode-extension-publish.yml",
            "          token: ${{ steps.submodule-token.outputs.token }}\n",
            "",
        ),
        "deploy-checkout-token-from-unknown-step": mutate(
            "reusable-deploy-site.yml",
            token,
            "      - name: Unrelated token\n        id: other-token\n",
        ),
        "shared-lint-secrets-inherit": with_lint_caller(
            LINT_CALLER_SECRETS,
            "    secrets: inherit\n",
        ),
        "shared-lint-extra-secret": with_lint_caller(
            "      CI_TOKEN_PROVIDER_APP_ID: ${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}\n",
            "      CI_TOKEN_PROVIDER_APP_ID: ${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}\n"
            "      CLOUDFLARE_API_TOKEN: ${{ secrets.CLOUDFLARE_API_TOKEN }}\n",
        ),
        "new-bare-checkout-yarn-job": {
            **workflows,
            "zz-new.yml": (
                "on: push\njobs:\n  build:\n    runs-on: ubuntu-latest\n"
                "    steps:\n      - uses: actions/checkout@v5\n"
                "      - run: yarn install --immutable\n"
            ),
        },
    }
    for name, mutated in mutations.items():
        try:
            validate(mutated)
        except ContractError:
            continue
        raise ContractError(f"negative mutation was accepted: {name}")

    # The allowlist can only shrink: an entry that no longer matches a job
    # that needs it is itself a failure.
    renamed = mutate("release.yml", "  build-macos:\n", "  build-macos-renamed:\n")
    try:
        validate(renamed)
    except ContractError:
        pass
    else:
        raise ContractError("a stale LEGACY_UNSCOPED_TOKEN_JOBS entry was accepted")
    return len(mutations) + 1


def main() -> int:
    workflows = {
        path.name: path.read_text(encoding="utf-8")
        for path in sorted(WORKFLOW_DIR.glob("*.yml"))
    }
    counts = validate(workflows)
    rejected = mutation_suite(workflows)
    print(
        f"{counts['yarn_jobs']} yarn jobs check out the private submodules "
        f"({len(LEGACY_UNSCOPED_TOKEN_JOBS)} with a legacy unscoped token); "
        f"{counts['absent_leg_jobs']} deliberate submodule-absent installs; "
        f"{counts['disabled_jobs']} disabled; {rejected} negative mutations rejected"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        sys.exit(1)
