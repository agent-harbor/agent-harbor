#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Workflows run metacraft-github-actions at `dev`, replayable at a commit.

`setup-reprobuild` and `setup-dev-env` come from our own action repository,
`metacraft-labs/metacraft-github-actions`. The operator decided on 2026-12-01
(decision (7); metacraft-pm `how-to-distribute-new-reprobuild-versions-internally.md`)
that consumers follow its `dev` branch instead of pinning a reviewed commit,
which is what bpp-answers-2026-11-25.md Part 6 had asked for and what this
contract used to enforce. Two requirements come with following `dev`: every
run's log names the actions commit it ran, and a failed run can be run again
by hand at that commit.

`uses:` takes no expression, and GitHub's re-run resolves `@dev` again, so the
second requirement needs the pattern of the actions repository's README,
"Following `dev`, and replaying a run at the same revision" (canonical copy:
its `replay/example-workflow.yml`): a `workflow_dispatch` input `mga-ref`
defaulting to `dev`, an `actions/checkout` of the repository at
`${{ inputs.mga-ref || 'dev' }}` into `.mga` without persisted credentials, an
inline step that reports the commit `.mga` is at, and the actions named as
`./.mga/<action>`. This contract checks every workflow file:

* no step or job names an action or reusable workflow of
  metacraft-github-actions by a remote reference (`@<sha>`, `@dev` or any
  other ref): a remote `@dev` use would not be named in the log and could
  not be replayed, so each runs from the `.mga` checkout;
* a workflow that runs a `./.mga/` action declares the `workflow_dispatch`
  input `mga-ref`, a string defaulting to `dev`;
* in each job, the first `./.mga/` action is preceded by that checkout (the
  repository, `ref: ${{ inputs.mga-ref || 'dev' }}`, `path: .mga`,
  `persist-credentials: false`) and then by the report step, exactly as the
  canonical snippet spells it, and no checkout of the workspace root follows
  the `.mga` checkout (it cleans the workspace and would remove `.mga`).

The workflows define the two steps once per file as YAML anchors and reuse
them by alias; the YAML loader resolves those, so each job is checked as
GitHub runs it. `setup-reprobuild` and `setup-dev-env` are the only actions of
the repository these workflows run; each must run at least once, so the
contract cannot pass with nothing to check.

`mutation_suite` applies each regression to the real workflow text and
requires the contract to reject it.
"""

from __future__ import annotations

from pathlib import Path
import re
import sys
from typing import Any

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = ROOT / ".github" / "workflows"

MGA_REPOSITORY = "metacraft-labs/metacraft-github-actions"
REPLAYED_ACTIONS = ("setup-reprobuild", "setup-dev-env")
LOCAL_PREFIX = "./.mga/"
MGA_REF_EXPRESSION = "${{ inputs.mga-ref || 'dev' }}"
# A remote reference to any action or reusable workflow of the repository,
# at any ref.
REMOTE_USE = re.compile(
    rf"{re.escape(MGA_REPOSITORY)}(?:/(?P<action>[^@\s#'\"]+))?@(?P<ref>[^\s#'\"]*)"
)
CHECKOUT = re.compile(r"^actions/checkout@")

# The report step's script, as replay/example-workflow.yml in
# metacraft-github-actions spells it (agents d9e73ecd).
REPORT_SCRIPT = """\
set -euo pipefail
sha="$(git -C .mga rev-parse HEAD)"
if [[ "$MGA_REF" =~ ^[0-9a-f]{40}$ && "$sha" != "$MGA_REF" ]]; then
  echo "::error::.mga is at $sha, not the requested $MGA_REF"
  exit 1
fi
echo "metacraft-github-actions: mga-ref '$MGA_REF' (SHA:$sha)"
echo "metacraft-github-actions \\`$MGA_REF\\` = \\`$sha\\`; replay with mga-ref=$sha" >>"$GITHUB_STEP_SUMMARY"
if exclude="$(git rev-parse --git-path info/exclude 2>/dev/null)"; then
  mkdir -p "$(dirname "$exclude")"
  grep -qxF /.mga/ "$exclude" 2>/dev/null || echo /.mga/ >>"$exclude"
fi
"""


class ContractError(Exception):
    """A workflow violates the contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def load(name: str, text: str) -> dict[str, Any]:
    # BaseLoader keeps every scalar a string (`on` stays `on`, `false` stays
    # `false`) and still resolves anchors and aliases.
    try:
        document = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"{name}: not valid YAML: {error}") from error
    require(isinstance(document, dict), f"{name}: not a YAML mapping")
    return document


def is_mga_checkout(step: dict[str, Any]) -> bool:
    with_ = step.get("with")
    return (
        bool(CHECKOUT.match(str(step.get("uses", ""))))
        and isinstance(with_, dict)
        and with_.get("repository") == MGA_REPOSITORY
    )


def check_mga_checkout(where: str, step: dict[str, Any]) -> None:
    with_ = step["with"]
    require(
        with_.get("ref") == MGA_REF_EXPRESSION,
        f"{where}: the metacraft-github-actions checkout must use "
        f"`ref: {MGA_REF_EXPRESSION}`, got {with_.get('ref')!r}",
    )
    require(
        with_.get("path") == ".mga",
        f"{where}: the metacraft-github-actions checkout must use `path: .mga`, "
        f"got {with_.get('path')!r}",
    )
    require(
        with_.get("persist-credentials") == "false",
        f"{where}: the metacraft-github-actions checkout must set "
        f"`persist-credentials: false`, got {with_.get('persist-credentials')!r}",
    )


def is_report_step(step: dict[str, Any]) -> bool:
    return "git -C .mga rev-parse HEAD" in str(step.get("run", ""))


def check_report_step(where: str, step: dict[str, Any]) -> None:
    env = step.get("env")
    require(
        isinstance(env, dict) and env.get("MGA_REF") == MGA_REF_EXPRESSION,
        f"{where}: the report step must set `MGA_REF: {MGA_REF_EXPRESSION}`",
    )
    require(step.get("shell") == "bash", f"{where}: the report step must use `shell: bash`")
    require(
        str(step.get("run", "")).strip() == REPORT_SCRIPT.strip(),
        f"{where}: the report step's script differs from replay/example-workflow.yml",
    )


def check_job(where: str, steps: list[Any]) -> int:
    """Check one job's steps; return how many `./.mga/` actions it runs."""

    checkout_at = None
    report_at = None
    uses_seen = 0
    for index, step in enumerate(steps):
        if not isinstance(step, dict):
            continue
        uses = str(step.get("uses", ""))
        label = f"{where}: step {index + 1} ({step.get('name', uses or 'run')})"
        if is_mga_checkout(step):
            check_mga_checkout(label, step)
            checkout_at = index
            report_at = None
            continue
        if CHECKOUT.match(uses) and checkout_at is not None:
            path = (step.get("with") or {}).get("path", "") if isinstance(step.get("with"), dict) else ""
            require(
                path not in ("", ".", "./"),
                f"{label}: a checkout of the workspace root after the "
                "metacraft-github-actions checkout cleans the workspace and removes .mga",
            )
        if is_report_step(step):
            check_report_step(label, step)
            if checkout_at is not None:
                report_at = index
            continue
        if uses.startswith(LOCAL_PREFIX):
            require(
                checkout_at is not None,
                f"{label}: {uses} runs before any checkout of metacraft-github-actions "
                "into .mga",
            )
            require(
                report_at is not None,
                f"{label}: {uses} runs without the step that reports the commit .mga is at",
            )
            uses_seen += 1
    return uses_seen


def check_dispatch_input(name: str, document: dict[str, Any]) -> None:
    triggers = document.get("on")
    dispatch = triggers.get("workflow_dispatch") if isinstance(triggers, dict) else None
    inputs = dispatch.get("inputs") if isinstance(dispatch, dict) else None
    mga_ref = inputs.get("mga-ref") if isinstance(inputs, dict) else None
    require(
        isinstance(mga_ref, dict),
        f"{name}: runs ./.mga/ actions but declares no `workflow_dispatch` input `mga-ref`",
    )
    require(
        mga_ref.get("default") == "dev",
        f"{name}: the `mga-ref` input must default to `dev`, got {mga_ref.get('default')!r}",
    )
    require(
        mga_ref.get("type") == "string",
        f"{name}: the `mga-ref` input must be a string, got {mga_ref.get('type')!r}",
    )


def validate(workflows: dict[str, str]) -> dict[str, int]:
    """Check every workflow; return how many times each replayed action runs."""

    counts = {action: 0 for action in REPLAYED_ACTIONS}
    for name, text in sorted(workflows.items()):
        for number, line in enumerate(text.splitlines(), start=1):
            match = REMOTE_USE.search(line)
            if match and re.match(r"^\s*(?:-\s+)?uses:", line):
                action = match["action"] or "(repository root)"
                raise ContractError(
                    f"{name}:{number}: {action}@{match['ref']} names "
                    "metacraft-github-actions by a remote reference; run it as "
                    f"`uses: {LOCAL_PREFIX}<action>` from the mga-ref checkout"
                )
        document = load(name, text)
        runs_local = 0
        for job_id, job in (document.get("jobs") or {}).items():
            if not isinstance(job, dict):
                continue
            steps = job.get("steps") or []
            runs_local += check_job(f"{name}: {job_id}", steps)
            for step in steps:
                if isinstance(step, dict):
                    uses = str(step.get("uses", ""))
                    for action in REPLAYED_ACTIONS:
                        if uses == f"{LOCAL_PREFIX}{action}":
                            counts[action] += 1
        if runs_local:
            check_dispatch_input(name, document)
    for action, count in counts.items():
        require(count > 0, f"no workflow runs {LOCAL_PREFIX}{action}; the contract has nothing to check")
    return counts


def mutation_suite(workflows: dict[str, str]) -> int:
    """Each regression applied to the real text must be refused."""

    target = "ci.yml"
    text = workflows[target]
    sha = "648b34cb917967a71048b7486f5f1ed0a2726dd6"
    input_block = re.search(r"\n      mga-ref:\n(?:        .*\n)+", text)
    require(input_block is not None, f"{target}: no mga-ref input block to mutate")
    checkout_tail = f"          ref: {MGA_REF_EXPRESSION}\n          path: .mga\n          persist-credentials: false\n"
    report_start = text.index("      - &mga-report\n")
    report_end = text.index("      # END mga-ref\n", report_start)
    dev_env_step = "      - name: Set up the Reprobuild dev environment\n        id: dev-env\n        uses: ./.mga/setup-dev-env\n"
    mutations = {
        "a reintroduced SHA pin": text.replace(
            f"uses: {LOCAL_PREFIX}setup-dev-env",
            f"uses: {MGA_REPOSITORY}/setup-dev-env@{sha} # dev, 2026-11-27",
            1,
        ),
        "a remote @dev use": text.replace(
            f"uses: {LOCAL_PREFIX}setup-reprobuild", f"uses: {MGA_REPOSITORY}/setup-reprobuild@dev", 1
        ),
        "a remote @dev use of another action of the repository": text.replace(
            dev_env_step,
            f"      - uses: {MGA_REPOSITORY}/setup-nix@dev\n\n" + dev_env_step,
            1,
        ),
        "a quoted remote use of a reusable workflow": text.replace(
            dev_env_step,
            f"      - uses: '{MGA_REPOSITORY}/.github/workflows/lint.yml@dev'\n\n" + dev_env_step,
            1,
        ),
        "a missing mga-ref input": text.replace(input_block[0], "\n", 1),
        "an mga-ref input not defaulting to dev": text.replace(
            input_block[0], input_block[0].replace("default: dev", "default: agents"), 1
        ),
        "a checkout at a hard-coded branch": text.replace(
            f"          ref: {MGA_REF_EXPRESSION}\n          path: .mga", "          ref: dev\n          path: .mga", 1
        ),
        "a checkout at a hard-coded commit": text.replace(
            f"          ref: {MGA_REF_EXPRESSION}\n          path: .mga", f"          ref: {sha}\n          path: .mga", 1
        ),
        "a checkout persisting credentials": text.replace(
            checkout_tail, checkout_tail.replace("persist-credentials: false", "persist-credentials: true"), 1
        ),
        "a checkout with default (persisted) credentials": text.replace(
            checkout_tail, checkout_tail.replace("          persist-credentials: false\n", ""), 1
        ),
        "a checkout into another path": text.replace(
            checkout_tail, checkout_tail.replace("path: .mga", "path: mga"), 1
        ),
        "a job without the mga checkout": text.replace("      - *mga-checkout\n", "", 1),
        "a missing report step": text[:report_start] + text[report_end:].replace("      - *mga-report\n", ""),
        "an edited report step": text.replace('(SHA:$sha)"', '($sha)"', 1),
        "a workspace checkout after .mga": text.replace(
            dev_env_step, "      - uses: actions/checkout@v5\n\n" + dev_env_step, 1
        ),
    }
    refused = 0
    for label, mutated in mutations.items():
        if mutated == text:
            raise AssertionError(f"mutation {label!r} did not change {target}")
        trial = {**workflows, target: mutated}
        try:
            validate(trial)
        except ContractError:
            refused += 1
            continue
        raise AssertionError(f"the contract accepted {label} in {target}")
    return refused


def main() -> int:
    workflows = {
        path.name: path.read_text(encoding="utf-8")
        for path in sorted(WORKFLOW_DIR.glob("*.yml"))
    }
    try:
        counts = validate(workflows)
    except ContractError as error:
        print(f"FAIL: {error}", file=sys.stderr)
        return 1
    refused = mutation_suite(workflows)
    detail = ", ".join(f"{count} {action}" for action, count in counts.items())
    print(f"ok: metacraft-github-actions runs from the mga-ref checkout ({detail}); {refused} mutations refused")
    return 0


if __name__ == "__main__":
    sys.exit(main())
