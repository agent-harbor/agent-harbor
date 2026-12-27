#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""DBISO-M5: the migration promotion gate is a range check SKIP cannot disable.

`.github/workflows/migration-promotion-gate.yml` is the required gate of pull
requests into `dev` and `stable` (specs/Database-Promotion-Gates.md § Gates by
branch, § The range check). This contract pins that:

* it triggers on `pull_request` into exactly `dev` and `stable`, unfiltered by
  path, and on `merge_group`, and on nothing else (no push, so nothing runs on
  `agents`);
* it has one job, `migration-promotion-gate` (the required status check's
  name), which carries exactly the same-repository condition (it runs for a
  pull request only when the pull request's branch is in this repository;
  a missing or any other condition is refused) and which nothing can mark as
  allowed to fail, on the self-hosted
  runners unless `CI_RUNNER_MODE` selects GitHub-hosted, with a full-history
  checkout before the check;
* the check step calls `scripts/hooks/check-migrations-append-only.py`
  directly, never through prek or pre-commit, and does not mention `SKIP`;
* the step, EXECUTED exactly as the workflow writes it in throw-away
  repositories, passes a pull request into `dev` that adds a migration
  properly and refuses one that edits a frozen migration, also with `SKIP`
  set; does the same in the merge queue; refuses a pull request into `stable`
  that adds a migration `dev` lacks and passes the promotion of `dev`'s tip;
  and refuses any other base branch.

`mutation_suite` applies each regression to the real workflow and script and
requires the contract to reject it.
"""

from concurrent.futures import ThreadPoolExecutor
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from typing import Any, Callable

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "migration-promotion-gate.yml"
SCRIPT_PATH = "scripts/hooks/check-migrations-append-only.py"
JOB = "migration-promotion-gate"
# The one condition the job carries, compared character for character with its `if:` as BaseLoader reads it.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
)
TARGETS = ["dev", "stable"]
FORBIDDEN_IN_STEP = ("prek", "pre-commit", "SKIP", "|| true", "|| :")

GIT_ENV = {
    "GIT_AUTHOR_NAME": "contract",
    "GIT_AUTHOR_EMAIL": "contract@localhost",
    "GIT_COMMITTER_NAME": "contract",
    "GIT_COMMITTER_EMAIL": "contract@localhost",
    "GIT_AUTHOR_DATE": "2026-10-26T00:00:00Z",
    "GIT_COMMITTER_DATE": "2026-10-26T00:00:00Z",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_SYSTEM": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


class ContractError(Exception):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def base_env() -> dict[str, str]:
    """The ambient environment without GIT_* (a hook may run this contract
    with GIT_DIR pointing at the host repository) and without SKIP."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_") and k != "SKIP"}
    env.update(GIT_ENV)
    env["PATH"] = os.path.dirname(sys.executable) + os.pathsep + env.get("PATH", "")
    return env


def git(cwd: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", *args], cwd=cwd, env=base_env(), capture_output=True, text=True, timeout=60, check=False
    )
    require(result.returncode == 0, f"git {' '.join(args)} failed: {result.stderr}")
    return result.stdout.strip()


def load(text: str) -> dict[str, Any]:
    try:
        # BaseLoader keeps every scalar a string and `on` a plain key.
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"invalid YAML: {error}") from error
    require(isinstance(workflow, dict), "workflow must be a mapping")
    return workflow


# --------------------------------------------------------------------------
# The workflow's shape
# --------------------------------------------------------------------------


def check_triggers(workflow: dict[str, Any]) -> None:
    triggers = workflow.get("on")
    require(isinstance(triggers, dict), "`on:` must be a mapping of events")
    require(
        set(triggers) == {"pull_request", "merge_group"},
        f"the gate triggers on pull_request and merge_group only, found {sorted(triggers)}",
    )
    pull_request = triggers["pull_request"]
    require(isinstance(pull_request, dict), "pull_request must list its branches")
    require(
        sorted(pull_request.get("branches") or []) == TARGETS,
        f"pull_request must cover exactly {TARGETS}, found {pull_request.get('branches')}",
    )
    require(
        set(pull_request) == {"branches"},
        f"pull_request must not be filtered by anything but its branches: {sorted(pull_request)}",
    )
    require(triggers["merge_group"] in ("", None, {}), "merge_group must not be filtered")


def gate_step_script(workflow: dict[str, Any]) -> str:
    """The `run:` of the check step: what the contract executes."""
    jobs = workflow.get("jobs") or {}
    require(list(jobs) == [JOB], f"the workflow must have exactly the job `{JOB}`, found {list(jobs)}")
    job = jobs[JOB]
    require(job.get("name") == JOB, f"job `{JOB}` must be named `{JOB}` (the required check's name)")
    require(
        job.get("if") == SAME_REPOSITORY,
        f"job `{JOB}` must carry exactly the same-repository condition, found {job.get('if')!r}",
    )
    for key in ("continue-on-error", "needs", "strategy"):
        require(key not in job, f"job `{JOB}` must not set `{key}`")
    # Self-hosted by default (metacraft-dev-guidelines ci-workflow-standards.md,
    # "When to use self-hosted vs. GitHub-hosted"): GitHub-hosted only through
    # the CI_RUNNER_MODE switch, whose fallback is the self-hosted labels.
    runs_on = str(job.get("runs-on", ""))
    require(
        "self-hosted" in runs_on,
        f"job `{JOB}` must run self-hosted unless CI_RUNNER_MODE selects GitHub-hosted, found {runs_on!r}",
    )
    steps = job.get("steps") or []
    checkouts = [s for s in steps if str(s.get("uses", "")).startswith("actions/checkout@")]
    require(len(checkouts) == 1, f"`{JOB}` needs exactly one checkout")
    require(
        (checkouts[0].get("with") or {}).get("fetch-depth") == "0",
        f"`{JOB}`'s checkout must fetch full history (`fetch-depth: 0`)",
    )
    for step in steps:
        for key in ("if", "continue-on-error"):
            require(key not in step, f"a step of `{JOB}` must not set `{key}`")
    runs = [s for s in steps if SCRIPT_PATH in str(s.get("run", ""))]
    require(len(runs) == 1, f"`{JOB}` must run {SCRIPT_PATH} in exactly one step")
    script = runs[0]["run"]
    require(f"python3 {SCRIPT_PATH}" in script, f"the step must call `python3 {SCRIPT_PATH}` directly")
    for needle in FORBIDDEN_IN_STEP:
        require(needle not in script, f"the check step must not mention `{needle}`")
    require(steps.index(checkouts[0]) < steps.index(runs[0]), "the check must run after the checkout")
    return script


# --------------------------------------------------------------------------
# Executing the step
# --------------------------------------------------------------------------


def load_guard(script_text: str, directory: Path):
    """The hook module, for checksums in the throw-away repositories."""
    path = directory / "guard.py"
    path.write_text(script_text, encoding="utf-8")
    spec = importlib.util.spec_from_file_location("migration_guard_contract", path)
    require(spec is not None and spec.loader is not None, "cannot load the hook")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class Repositories:
    """An `origin` with `stable` (genesis), `dev` (+ widgets) and pull
    request heads, and a full clone like actions/checkout `fetch-depth: 0`.

    Heads (each a commit whose tree a pull request's merge commit would have):
      add_on_dev      dev + a properly ordered migration
      edit_on_dev     dev with the widgets migration edited (frozen)
      hotfix_on_stable stable + a migration dev lacks
    """

    SQLITE = "crates/ah-local-db/migrations"
    POSTGRES = "crates/ah-local-db/migrations/postgres"

    def __init__(self, tmp: Path, script_text: str):
        self.tmp = tmp
        self.guard = load_guard(script_text, tmp)
        self.seed = tmp / "seed"
        self.seed.mkdir()
        git(self.seed, "init", "--quiet", "--initial-branch=stable")
        self.write(SCRIPT_PATH, script_text)
        self.migration(20260921000001, "genesis", "CREATE TABLE a (id TEXT);\n")
        self.stable = self.commit("genesis")
        git(self.seed, "checkout", "--quiet", "-b", "dev")
        self.migration(20260922000001, "widgets", "CREATE TABLE widgets (id TEXT);\n")
        self.dev = self.commit("widgets")
        self.add_on_dev = self.branch("dev", "add", lambda: self.migration(20260923000001, "gadgets", "CREATE TABLE g (id TEXT);\n"))
        self.edit_on_dev = self.branch(
            "dev", "edit", lambda: self.write(f"{self.SQLITE}/20260922000001_widgets.up.sql", "CREATE TABLE widgets (id TEXT, n INT);\n")
        )
        self.hotfix_on_stable = self.branch(
            "stable", "hotfix", lambda: self.migration(20260923000001, "hotfix", "CREATE TABLE h (id TEXT);\n")
        )
        git(self.seed, "checkout", "--quiet", "dev")
        self.origin = tmp / "origin.git"
        git(tmp, "clone", "--quiet", "--bare", str(self.seed), str(self.origin))
        self.checkout = tmp / "checkout"
        git(tmp, "clone", "--quiet", "--no-local", self.origin.as_uri(), str(self.checkout))
        # Pull request heads are fetched objects, as refs/pull/N/merge are.
        git(self.checkout, "fetch", "--quiet", "origin", "+refs/heads/*:refs/remotes/origin/*")

    def write(self, relative: str, text: str) -> None:
        path = self.seed / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def migration(self, version: int, description: str, up: str) -> None:
        for root in (self.SQLITE, self.POSTGRES):
            self.write(f"{root}/{version}_{description}.up.sql", up)
            self.write(f"{root}/{version}_{description}.down.sql", "SELECT 1;\n")
        lines = []
        for root in (self.SQLITE, self.POSTGRES):
            for file in sorted((self.seed / root).iterdir()):
                if file.is_file():
                    lines.append(f"{self.guard.sql_checksum(file.read_text(encoding='utf-8'))}  {root}/{file.name}")
        self.write(self.guard.MANIFEST_PATH, "\n".join(lines) + "\n")

    def commit(self, message: str) -> str:
        git(self.seed, "add", "-A")
        git(self.seed, "commit", "--quiet", "-m", message)
        return git(self.seed, "rev-parse", "HEAD")

    def branch(self, start: str, name: str, change: Callable[[], None]) -> str:
        git(self.seed, "checkout", "--quiet", "-b", name, start)
        change()
        return self.commit(name)


def run_step(script: str, repos: Repositories, event: str, base_branch: str, head: str, **extra: str) -> subprocess.CompletedProcess[str]:
    """Run the step's `run:` as GitHub Actions does (`bash -e -o pipefail`,
    https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstepsshell)
    with the event's values in the step's env."""
    git(repos.checkout, "checkout", "--quiet", "--detach", head)
    base_sha = git(repos.checkout, "rev-parse", f"origin/{base_branch}")
    env = base_env()
    env.update(
        EVENT_NAME=event,
        GITHUB_SHA=head,
        PR_BASE_REF=base_branch if event == "pull_request" else "",
        PR_BASE_SHA=base_sha if event == "pull_request" else "",
        MQ_BASE_REF=f"refs/heads/{base_branch}" if event == "merge_group" else "",
        MQ_BASE_SHA=base_sha if event == "merge_group" else "",
    )
    env.update(extra)
    step = repos.tmp / "step.sh"
    step.write_text(script, encoding="utf-8")
    return subprocess.run(
        ["bash", "--noprofile", "--norc", "-eo", "pipefail", str(step)],
        cwd=repos.checkout,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )


def expect(result: subprocess.CompletedProcess[str], passes: bool, case: str) -> None:
    detail = f"exit {result.returncode}\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}"
    if passes:
        require(result.returncode == 0, f"{case}: the gate must pass; {detail}")
    else:
        require(result.returncode != 0, f"{case}: the gate must refuse; {detail}")


def check_gate_step(script: str, script_text: str) -> None:
    with tempfile.TemporaryDirectory(prefix="migration-gate-") as tmp:
        repos = Repositories(Path(tmp), script_text)
        skip = "migrations-append-only,migration-promotion-gate"
        expect(run_step(script, repos, "pull_request", "dev", repos.add_on_dev), True, "PR into dev adding a migration")
        expect(run_step(script, repos, "pull_request", "dev", repos.edit_on_dev), False, "PR into dev editing a frozen migration")
        expect(
            run_step(script, repos, "pull_request", "dev", repos.edit_on_dev, SKIP=skip),
            False,
            "PR into dev editing a frozen migration, with SKIP set",
        )
        expect(run_step(script, repos, "merge_group", "dev", repos.add_on_dev), True, "merge queue adding a migration")
        expect(run_step(script, repos, "merge_group", "dev", repos.edit_on_dev), False, "merge queue editing a frozen migration")
        expect(
            run_step(script, repos, "pull_request", "stable", repos.hotfix_on_stable),
            False,
            "PR into stable adding a migration dev lacks",
        )
        expect(run_step(script, repos, "pull_request", "stable", repos.dev), True, "PR promoting dev's tip into stable")
        expect(
            run_step(script, repos, "pull_request", "dev", repos.add_on_dev, PR_BASE_REF="agents"),
            False,
            "PR into a branch the gate does not cover",
        )


# --------------------------------------------------------------------------
# Entry points
# --------------------------------------------------------------------------


def migration_promotion_gate_contract(workflow_text: str, script_text: str) -> None:
    workflow = load(workflow_text)
    check_triggers(workflow)
    script = gate_step_script(workflow)
    check_gate_step(script, script_text)


def mutation_suite(workflow_text: str, script_text: str) -> int:
    """Prove the contract rejects each regression it exists to catch."""

    def mutate(text: str, old: str, new: str) -> str:
        require(old in text, f"mutation source missing: {old!r}")
        return text.replace(old, new, 1)

    call = "          python3 scripts/hooks/check-migrations-append-only.py \\\n"
    job_if = f"  {JOB}:\n    if: {SAME_REPOSITORY}\n"
    workflow_mutations = {
        "shallow-checkout": mutate(workflow_text, "          fetch-depth: 0\n", ""),
        "swallowed": mutate(workflow_text, '            "${require_in[@]}"\n', '            "${require_in[@]}" || true\n'),
        "through-prek": mutate(workflow_text, call, "          SKIP=\"${SKIP:-}\" prek run migrations-append-only --all-files # \\\n"),
        "stable-without-dev-check": mutate(workflow_text, "stable) require_in=(--require-in origin/dev) ;;", "stable) ;;"),
        "no-merge-queue": mutate(workflow_text, "  merge_group:\n", ""),
        "push-trigger": mutate(workflow_text, "  merge_group:\n", "  merge_group:\n  push:\n    branches:\n      - agents\n"),
        "dev-only": mutate(workflow_text, "      - dev\n      - stable\n", "      - dev\n"),
        "path-filtered": mutate(workflow_text, "      - stable\n  merge_group:", "      - stable\n    paths:\n      - crates/**\n  merge_group:"),
        "allowed-to-fail": mutate(workflow_text, "    timeout-minutes: 30\n", "    timeout-minutes: 30\n    continue-on-error: true\n"),
        "target-is-head": mutate(workflow_text, '--target "origin/${target}"', '--target "${GITHUB_SHA}"'),
        "any-base-accepted": mutate(
            workflow_text,
            '              echo "::error::migration-promotion-gate covers dev and stable, not ${target}"\n              exit 1\n',
            '              echo "::notice::not covered"\n              exit 0\n',
        ),
        "renamed-job": mutate(workflow_text, "    name: migration-promotion-gate\n", "    name: Migration gate\n"),
        "condition-changed": mutate(
            workflow_text,
            job_if,
            f"  {JOB}:\n    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo.owner.login"
            " == github.repository_owner\n",
        ),
        "condition-removed": mutate(workflow_text, job_if, f"  {JOB}:\n"),
        "condition-extra-clause": mutate(
            workflow_text, job_if, f"  {JOB}:\n    if: ({SAME_REPOSITORY}) && (github.run_attempt == '1')\n"
        ),
        "github-hosted-only": mutate(
            workflow_text,
            "    runs-on: ${{ vars.CI_RUNNER_MODE == 'github-hosted' && 'ubuntu-latest' || fromJSON('[\"self-hosted\",\"linux\",\"x64\"]') }}\n",
            "    runs-on: ubuntu-latest\n",
        ),
    }
    script_mutations = {
        "script-reads-skip": mutate(
            script_text,
            "def range_check(range_spec: str, target: str, require_in: str | None) -> int:\n",
            "def range_check(range_spec: str, target: str, require_in: str | None) -> int:\n"
            "    if 'migration-promotion-gate' in os.environ.get('SKIP', ''):\n        return 0\n",
        ),
        "script-ignores-frozen-edits": mutate(
            script_text,
            "    findings.extend(frozen_file_findings(frozen, head, flattened))\n    findings.extend(manifest_findings",
            "    findings.extend(manifest_findings",
        ),
        "script-ignores-require-in": mutate(
            script_text,
            "        findings.extend(require_in_findings(head, require_in))\n",
            "        pass\n",
        ),
    }
    cases: list[tuple[str, Callable[[], None]]] = [
        (name, lambda m=mutated: migration_promotion_gate_contract(m, script_text))
        for name, mutated in workflow_mutations.items()
    ] + [
        (name, lambda m=mutated: migration_promotion_gate_contract(workflow_text, m))
        for name, mutated in script_mutations.items()
    ]

    # Mutations that must be refused for one specific reason: the contract's message must contain this text.
    expected_refusals = {
        name: f"job `{JOB}` must carry exactly the same-repository condition"
        for name in ("condition-changed", "condition-removed", "condition-extra-clause")
    }

    def survived(case: tuple[str, Callable[[], None]]) -> str | None:
        name, check = case
        try:
            check()
        except ContractError as error:
            expected = expected_refusals.get(name)
            if expected is not None and expected not in str(error):
                return f"{name} (refused for another reason: {str(error).splitlines()[0]})"
            return None
        return name

    with ThreadPoolExecutor(max_workers=min(4, os.cpu_count() or 1)) as pool:
        survivors = [name for name in pool.map(survived, cases) if name]
    require(not survivors, f"negative mutation(s) were accepted: {survivors}")
    return len(cases)


def main() -> int:
    require(shutil.which("git") is not None, "git is required")
    workflow_text = WORKFLOW.read_text(encoding="utf-8")
    script_text = (ROOT / SCRIPT_PATH).read_text(encoding="utf-8")
    migration_promotion_gate_contract(workflow_text, script_text)
    rejected = mutation_suite(workflow_text, script_text)
    print(f"migration_promotion_gate_contract: passed; {rejected} negative mutations rejected")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        sys.exit(1)
