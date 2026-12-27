#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""DBISO-M1: release builds come only from commits on a release ref.

`.github/workflows/release.yml` builds with `AH_BUILD_CHANNEL=release`, which
makes a build use the release state roots
(specs/Local-State-Channels.md § Build channels). This contract,
`release_workflow_checks_ancestry_against_release_refs`, pins that it does so
only after its `release-ref-check` job has proven, with full history, that
the commit is an ancestor of a branch in `release-refs.toml` and that the
checkout is clean:

* the ancestry step is EXECUTED, exactly as the workflow writes it, in
  throw-away git repositories: with the interim release refs it passes for a
  commit only on `agents` and fails for a commit only on a feature branch;
  with the steady-state list (the interim list without `agents`) it fails for
  the `agents`-only commit. Negative control: a commit on `stable` passes with
  both lists. It also fails for a dirty checkout, a shallow clone and an
  unfetched release ref, so missing data never reads as "on a release ref";
* the check job's checkout is deterministic on a persistent self-hosted
  runner (`release_check_ignores_stale_submodule_worktrees`). actions/checkout
  without `submodules:` cleans and resets the superproject only, so a
  workspace reused from an earlier job keeps that job's submodule worktrees at
  whatever commits it left them, and `--require-clean` then reports
  ` M platform` for a submodule this job never checked out (release dry run
  43763516415 on agent-harbor-001;
  issues/2026-11-16-the-release-ref-check-fails-on-a-persistent-runner-whose-workspace-keeps-another-jobs-submodule-worktrees.org).
  Every step between the checkout and the ancestry step is EXECUTED, exactly
  as the workflow writes it, in a checkout whose submodule worktree an earlier
  "job" left at a non-pinned commit with untracked files in it, after the
  superproject-only clean and reset actions/checkout performs: the job must
  pass. Negative controls: a modified superproject file and a moved gitlink
  in the superproject's index still fail, so the normalisation does not hide
  a changed submodule pin of the commit being released;
* the tracked `release-refs.toml` is the interim list, and the script's
  strict reader agrees with a real TOML parser on it, and refuses malformed
  files;
* every job of release.yml depends on `release-ref-check` (directly or
  through another job), every build job directly; build jobs set
  `AH_BUILD_CHANNEL: release` in their job-level `env:`, and nothing else in
  the workflow sets or mentions the variable.

DBISO-M5 adds `release_workflow_has_no_migration_range_step`: release.yml
runs the ancestry and clean-checkout check and no migration range check (the
range check gates promotion into `dev` and `stable`; a release cut from
`agents` during the interim is protected by the flatten instead,
specs/Database-Promotion-Gates.md § Release refs outside the dev gates), and
no workflow triggers on pushes to `agents`, evaluated with the branch-filter
semantics of tests/agents_branch_ci_contract.py.

`mutation_suite` applies regressions to the real workflow and script and
requires the contract to reject each one.
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
from typing import Any, Callable

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "release.yml"
# The cloud launcher workflow also builds release-channel outputs (the OSS Hub
# appliance images), so it carries the same ancestry guard.
LAUNCHER_WORKFLOW = ROOT / ".github" / "workflows" / "cloud-launcher-release.yml"
SCRIPT_PATH = "scripts/check-release-ref-ancestry.sh"
# Run by the check job right after its checkout: it removes the submodule
# worktrees an earlier job left in a reused workspace.
NORMALISE_PATH = "scripts/deinit-unrequested-submodules.sh"
REFS_PATH = "release-refs.toml"

CHECK_JOB = "release-ref-check"
CHANNEL_VARIABLE = "AH_BUILD_CHANNEL"
INTERIM_REFS = ["agents", "dev", "stable"]
STEADY_STATE_REFS = ["dev", "stable"]
# Jobs without other dependencies that build nothing, and so need the check
# but not the channel: the last two publish an existing release's MSIs again,
# and install published packages on each distribution.
NON_BUILD_ROOT_JOBS = {"generate-install-script", "republish-windows", "test-distro-install"}

# Deterministic commits in the throw-away repositories.
GIT_ENV = {
    "GIT_AUTHOR_NAME": "contract",
    "GIT_AUTHOR_EMAIL": "contract@localhost",
    "GIT_COMMITTER_NAME": "contract",
    "GIT_COMMITTER_EMAIL": "contract@localhost",
    "GIT_AUTHOR_DATE": "2026-10-25T00:00:00Z",
    "GIT_COMMITTER_DATE": "2026-10-25T00:00:00Z",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_SYSTEM": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


class ContractError(Exception):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def load(text: str) -> dict[str, Any]:
    try:
        # BaseLoader keeps every scalar a string, exactly as written.
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"invalid YAML: {error}") from error
    require(isinstance(workflow, dict), "workflow must be a mapping")
    return workflow


def needs_of(job: dict[str, Any]) -> list[str]:
    needs = job.get("needs") or []
    return [needs] if isinstance(needs, str) else list(needs)


def git(cwd: Path, *args: str) -> str:
    result = subprocess.run(
        ["git", *args],
        cwd=cwd,
        env={**os.environ, **GIT_ENV},
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    require(result.returncode == 0, f"git {' '.join(args)} failed: {result.stderr}")
    return result.stdout.strip()


def refs_file_text(refs: list[str]) -> str:
    items = ", ".join(f'"{ref}"' for ref in refs)
    return f"# release refs\nrefs = [{items}]\n"


# --------------------------------------------------------------------------
# The workflow's shape
# --------------------------------------------------------------------------


def ancestry_step_script(workflow: dict[str, Any]) -> str:
    """The `run:` of the check job's ancestry step: what the test executes."""
    jobs = workflow.get("jobs") or {}
    require(CHECK_JOB in jobs, f"release.yml has no `{CHECK_JOB}` job")
    check = jobs[CHECK_JOB]
    require(not needs_of(check), f"`{CHECK_JOB}` must not wait for another job")
    steps = check.get("steps") or []
    checkouts = [s for s in steps if str(s.get("uses", "")).startswith("actions/checkout@")]
    require(len(checkouts) == 1, f"`{CHECK_JOB}` needs exactly one checkout")
    require(
        (checkouts[0].get("with") or {}).get("fetch-depth") == "0",
        f"`{CHECK_JOB}`'s checkout must fetch full history (`fetch-depth: 0`)",
    )
    runs = [s for s in steps if SCRIPT_PATH in str(s.get("run", ""))]
    require(len(runs) == 1, f"`{CHECK_JOB}` must run {SCRIPT_PATH} in exactly one step")
    script = runs[0]["run"]
    require("--require-clean" in script, f"the ancestry step must pass --require-clean")
    require(
        steps.index(checkouts[0]) < steps.index(runs[0]),
        "the ancestry step must run after the checkout",
    )
    return script


def check_job_steps(workflow: dict[str, Any]) -> list[str]:
    """The `run:` of every step from the check job's checkout up to and
    including its ancestry step, in order: what a run executes against the
    checkout before the verdict. Each must be a `run:` step."""
    check = (workflow.get("jobs") or {})[CHECK_JOB]
    steps = check.get("steps") or []
    checkout = next(s for s in steps if str(s.get("uses", "")).startswith("actions/checkout@"))
    submodules = (checkout.get("with") or {}).get("submodules", "false")
    require(
        submodules == "false",
        f"`{CHECK_JOB}`'s checkout must not check out submodules (it needs "
        f"neither them nor their token), found `submodules: {submodules}`",
    )
    start = steps.index(checkout) + 1
    end = next(i for i, s in enumerate(steps) if SCRIPT_PATH in str(s.get("run", "")))
    between = steps[start : end + 1]
    for step in between:
        require(
            "run" in step and "uses" not in step and "if" not in step,
            f"`{CHECK_JOB}`: every step between the checkout and the ancestry step "
            f"must be an unconditional `run:` step, found {step}",
        )
    return [str(step["run"]) for step in between]


def check_job_graph(workflow: dict[str, Any]) -> None:
    jobs = workflow.get("jobs") or {}
    require(
        CHANNEL_VARIABLE not in (workflow.get("env") or {}),
        f"workflow-level `env:` must not set {CHANNEL_VARIABLE}: it would reach "
        f"`{CHECK_JOB}`'s own run and every job, checked or not",
    )

    def depends_on_check(name: str, seen: frozenset[str] = frozenset()) -> bool:
        require(name not in seen, f"dependency cycle through {name}")
        direct = needs_of(jobs[name])
        return CHECK_JOB in direct or any(
            depends_on_check(dep, seen | {name}) for dep in direct if dep in jobs
        )

    for name, job in jobs.items():
        if name == CHECK_JOB:
            continue
        require(depends_on_check(name), f"job `{name}` does not depend on `{CHECK_JOB}`")
        direct = needs_of(job)
        job_env = job.get("env") or {}
        if not direct or direct == [CHECK_JOB]:
            # A root job apart from the check: it must need the check itself.
            require(direct == [CHECK_JOB], f"build job `{name}` must need `{CHECK_JOB}`")
            if name not in NON_BUILD_ROOT_JOBS:
                require(
                    job_env.get(CHANNEL_VARIABLE) == "release",
                    f"build job `{name}` must set `{CHANNEL_VARIABLE}: release` in its "
                    "job-level `env:`",
                )
        if CHANNEL_VARIABLE in job_env:
            require(
                CHECK_JOB in direct and job_env[CHANNEL_VARIABLE] == "release",
                f"job `{name}` sets {CHANNEL_VARIABLE} without directly needing "
                f"`{CHECK_JOB}`, or to a value other than `release`",
            )
        for index, step in enumerate(job.get("steps") or []):
            label = f"{name} step {step.get('name') or step.get('uses') or index}"
            require(
                CHANNEL_VARIABLE not in (step.get("env") or {}),
                f"{label}: sets {CHANNEL_VARIABLE} in a step `env:`; only build "
                "jobs set it, job-wide",
            )
            for key in ("run", "with"):
                require(
                    CHANNEL_VARIABLE not in str(step.get(key, "")),
                    f"{label}: mentions {CHANNEL_VARIABLE} in `{key}:`; only build "
                    "jobs set it, job-wide",
                )


# --------------------------------------------------------------------------
# Executing the ancestry step
# --------------------------------------------------------------------------


class Repositories:
    """An `origin` with release and feature branches, and a full clone.

    History (each commit adds a file):

        base ── on stable, dev and agents (the negative control)
          └─ agents_only ── on agents only
               └─ feature_only ── on feature/x only

    `base` holds the ancestry script and `release-refs.toml`, so every
    commit's checkout has them, as a release checkout would.
    """

    def __init__(self, tmp: Path, script_text: str, refs: list[str]):
        self.tmp = tmp
        seed = tmp / "seed"
        seed.mkdir()
        git(seed, "init", "--quiet", "--initial-branch=stable")
        (seed / "scripts").mkdir()
        script = seed / SCRIPT_PATH
        script.write_text(script_text, encoding="utf-8")
        script.chmod(0o755)
        (seed / REFS_PATH).write_text(refs_file_text(refs), encoding="utf-8")
        git(seed, "add", "-A")
        git(seed, "commit", "--quiet", "-m", "base")
        self.base = git(seed, "rev-parse", "HEAD")
        git(seed, "branch", "dev")
        git(seed, "checkout", "--quiet", "-b", "agents")
        (seed / "agents.txt").write_text("agents\n", encoding="utf-8")
        git(seed, "add", "-A")
        git(seed, "commit", "--quiet", "-m", "agents only")
        self.agents_only = git(seed, "rev-parse", "HEAD")
        git(seed, "checkout", "--quiet", "-b", "feature/x")
        (seed / "feature.txt").write_text("feature\n", encoding="utf-8")
        git(seed, "add", "-A")
        git(seed, "commit", "--quiet", "-m", "feature only")
        self.feature_only = git(seed, "rev-parse", "HEAD")

        self.origin = tmp / "origin.git"
        git(tmp, "clone", "--quiet", "--bare", str(seed), str(self.origin))

    def clone(self, name: str, *extra: str) -> Path:
        """A clone like actions/checkout with `fetch-depth: 0` (all branches as
        refs/remotes/origin/*), or shallow when `extra` says so."""
        path = self.tmp / name
        git(self.tmp, "clone", "--quiet", "--no-local", *extra, self.origin.as_uri(), str(path))
        return path


def run_step(script: str, checkout: Path, commit: str) -> subprocess.CompletedProcess[str]:
    """Run the step's `run:` as GitHub Actions does (`bash -e -o pipefail`,
    https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstepsshell)
    for a run of `commit` checked out in `checkout`."""
    git(checkout, "checkout", "--quiet", "--detach", commit)
    step = checkout.parent / f"{checkout.name}-step.sh"
    step.write_text(script, encoding="utf-8")
    return subprocess.run(
        ["bash", "--noprofile", "--norc", "-eo", "pipefail", str(step)],
        cwd=checkout,
        env={**os.environ, **GIT_ENV, "GITHUB_SHA": commit},
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )


def expect(result: subprocess.CompletedProcess[str], passes: bool, case: str) -> None:
    detail = f"exit {result.returncode}\nstdout:\n{result.stdout}\nstderr:\n{result.stderr}"
    if passes:
        require(result.returncode == 0, f"{case}: the ancestry step must pass; {detail}")
    else:
        require(result.returncode != 0, f"{case}: the ancestry step must fail; {detail}")


def check_ancestry_step(script: str, script_text: str) -> None:
    for refs, agents_passes in ((INTERIM_REFS, True), (STEADY_STATE_REFS, False)):
        label = f"refs={refs}"
        with tempfile.TemporaryDirectory(prefix="release-ancestry-") as tmp:
            repos = Repositories(Path(tmp), script_text, refs)
            checkout = repos.clone("checkout")
            expect(run_step(script, checkout, repos.base), True, f"{label}: commit on stable")
            expect(
                run_step(script, checkout, repos.agents_only),
                agents_passes,
                f"{label}: commit only on agents",
            )
            expect(
                run_step(script, checkout, repos.feature_only),
                False,
                f"{label}: commit only on a feature branch",
            )

            # A dirty checkout fails even for a commit on stable.
            git(checkout, "checkout", "--quiet", "--detach", repos.base)
            (checkout / "untracked.txt").write_text("dirt\n", encoding="utf-8")
            expect(run_step(script, checkout, repos.base), False, f"{label}: dirty checkout")
            (checkout / "untracked.txt").unlink()

            # A shallow clone cannot prove ancestry, so it fails.
            shallow = repos.clone("shallow", "--depth=1", "--no-single-branch")
            expect(run_step(script, shallow, repos.base), False, f"{label}: shallow clone")

            # An unfetched release ref fails instead of being skipped.
            git(checkout, "update-ref", "-d", "refs/remotes/origin/dev")
            expect(run_step(script, checkout, repos.base), False, f"{label}: unfetched ref")


def git_file(cwd: Path, *args: str) -> str:
    """git with the file transport allowed for submodules, which git 2.38.1+
    refuses by default (CVE-2022-39253); only the test's local fixtures use it."""
    return git(cwd, "-c", "protocol.file.allow=always", *args)


def run_job_steps(scripts: list[str], checkout: Path, commit: str) -> subprocess.CompletedProcess[str]:
    """Run `scripts` in order in `checkout`, as the runner runs the job's
    steps (each with `bash -e -o pipefail`), stopping at the first failure."""
    result: subprocess.CompletedProcess[str] | None = None
    for index, script in enumerate(scripts):
        step = checkout.parent / f"{checkout.name}-job-step-{index}.sh"
        step.write_text(script, encoding="utf-8")
        result = subprocess.run(
            ["bash", "--noprofile", "--norc", "-eo", "pipefail", str(step)],
            cwd=checkout,
            env={**os.environ, **GIT_ENV, "GITHUB_SHA": commit},
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )
        if result.returncode != 0:
            break
    require(result is not None, "no job steps to run")
    return result


def reuse_workspace(checkout: Path, commit: str) -> None:
    """What actions/checkout@v5 does to an existing workspace (its
    git-directory-helper `prepareExistingDirectory` and the checkout that
    follows, https://github.com/actions/checkout/blob/v5/src/git-directory-helper.ts):
    `git clean -ffdx` and `git reset --hard HEAD` in the superproject only,
    then a forced detached checkout of the commit. Submodule worktrees are not
    touched without `submodules:`."""
    git(checkout, "clean", "-ffdx")
    git(checkout, "reset", "--hard", "HEAD")
    git(checkout, "checkout", "--quiet", "--force", "--detach", commit)


def check_stale_submodule_worktree(job_scripts: list[str], files: dict[str, str]) -> None:
    """The check job passes in a workspace an earlier job left with a
    submodule worktree at another commit, and still fails for a dirty
    superproject or a moved gitlink."""
    with tempfile.TemporaryDirectory(prefix="release-ancestry-submodule-") as tmp_name:
        tmp = Path(tmp_name)
        sub_seed = tmp / "sub-seed"
        sub_seed.mkdir()
        git(sub_seed, "init", "--quiet", "--initial-branch=main")
        (sub_seed / "a.txt").write_text("pinned\n", encoding="utf-8")
        git(sub_seed, "add", "-A")
        git(sub_seed, "commit", "--quiet", "-m", "pinned")
        pinned = git(sub_seed, "rev-parse", "HEAD")
        (sub_seed / "a.txt").write_text("newer\n", encoding="utf-8")
        git(sub_seed, "commit", "--quiet", "-am", "newer")
        newer = git(sub_seed, "rev-parse", "HEAD")
        sub_origin = tmp / "sub.git"
        git(tmp, "clone", "--quiet", "--bare", str(sub_seed), str(sub_origin))

        seed = tmp / "seed"
        seed.mkdir()
        git(seed, "init", "--quiet", "--initial-branch=stable")
        for path, text in files.items():
            target = seed / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(text, encoding="utf-8")
            if path.endswith(".sh"):
                target.chmod(0o755)
        (seed / "tracked.txt").write_text("tracked\n", encoding="utf-8")
        git_file(seed, "submodule", "add", "--quiet", sub_origin.as_uri(), "platform")
        git(seed / "platform", "checkout", "--quiet", pinned)
        git(seed, "add", "-A")
        git(seed, "commit", "--quiet", "-m", "base with a submodule")
        base = git(seed, "rev-parse", "HEAD")
        git(seed, "branch", "dev")
        git(seed, "branch", "agents")
        origin = tmp / "origin.git"
        git(tmp, "clone", "--quiet", "--bare", str(seed), str(origin))

        def fresh(name: str) -> Path:
            path = tmp / name
            git(tmp, "clone", "--quiet", "--no-local", origin.as_uri(), str(path))
            return path

        def stale(name: str) -> Path:
            """A workspace an earlier recursive-checkout job left with the
            submodule at a non-pinned commit and with untracked files in it,
            reused by this job's checkout."""
            path = fresh(name)
            git_file(path, "submodule", "update", "--quiet", "--init")
            git(path / "platform", "checkout", "--quiet", newer)
            (path / "platform" / "left-by-an-earlier-job.txt").write_text("x\n", encoding="utf-8")
            reuse_workspace(path, base)
            return path

        def normalise(path: Path) -> None:
            """Run the steps before the ancestry step, if there are any: a
            workflow without them (a mutation) must still reach the negative
            controls below and be judged by them."""
            if job_scripts[:-1]:
                run_job_steps(job_scripts[:-1], path, base)

        # A workspace never used before: the case that always passed.
        expect(run_job_steps(job_scripts, fresh("fresh"), base), True, "fresh checkout")

        # The failure of dry run 43763516415: a reused workspace whose
        # submodule worktree is at another commit.
        expect(
            run_job_steps(job_scripts, stale("stale"), base),
            True,
            "reused workspace with a stale submodule worktree",
        )

        # Negative control: a modified superproject file still fails.
        dirty = stale("dirty")
        normalise(dirty)
        (dirty / "tracked.txt").write_text("changed\n", encoding="utf-8")
        expect(run_job_steps(job_scripts[-1:], dirty, base), False, "dirty superproject file")

        # Negative control: a gitlink moved in the superproject's index (a
        # changed pin of the release commit) still fails.
        moved = stale("moved")
        normalise(moved)
        git(moved, "update-index", "--cacheinfo", f"160000,{newer},platform")
        expect(run_job_steps(job_scripts[-1:], moved, base), False, "moved submodule pin")


# --------------------------------------------------------------------------
# The release refs file
# --------------------------------------------------------------------------


def print_refs(script: Path, refs_file: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["bash", str(script), "--refs-file", str(refs_file), "--print-refs"],
        env={**os.environ, **GIT_ENV},
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )


MALFORMED_REFS_FILES = [
    "",
    "# only a comment\n",
    "refs = []\n",
    'refs = ["agents", "agents"]\n',
    'refs = ["agents",, "dev"]\n',
    "refs = [agents]\n",
    "refs = ['agents']\n",
    'refs = ["-agents"]\n',
    'refs = ["a..b"]\n',
    'refs = ["agents"]\nrefs = ["dev"]\n',
    'refs = ["agents"]\nfreeze = true\n',
    '[release]\nrefs = ["agents"]\n',
    'refs = ["agents#x"]\n',
    'refs = ["agents"\n',
]


def check_refs_file(script: Path) -> None:
    tracked = ROOT / REFS_PATH
    with tracked.open("rb") as handle:
        parsed = tomllib.load(handle)
    require(
        parsed == {"refs": INTERIM_REFS},
        f"{REFS_PATH} must be exactly the interim list {INTERIM_REFS} during the "
        f"campaign's interim, found {parsed}",
    )
    result = print_refs(script, tracked)
    require(
        result.returncode == 0 and result.stdout.split() == INTERIM_REFS,
        f"the script must read {REFS_PATH} as TOML does: {result.stdout!r} {result.stderr!r}",
    )

    with tempfile.TemporaryDirectory(prefix="release-refs-") as tmp:
        candidate = Path(tmp) / REFS_PATH
        # Valid spellings: multi-line, trailing comma, trailing comments.
        valid = '# c\nrefs = [ # c\n  "dev",\n  "stable", # c\n]\n'
        candidate.write_text(valid, encoding="utf-8")
        result = print_refs(script, candidate)
        require(
            result.returncode == 0
            and result.stdout.split() == tomllib.loads(valid)["refs"] == STEADY_STATE_REFS,
            f"a valid multi-line refs file was misread: {result.stdout!r} {result.stderr!r}",
        )
        for text in MALFORMED_REFS_FILES:
            candidate.write_text(text, encoding="utf-8")
            result = print_refs(script, candidate)
            require(
                result.returncode != 0,
                f"a malformed refs file was accepted: {text!r} -> {result.stdout!r}",
            )


# --------------------------------------------------------------------------
# No migration range check in the release workflow (DBISO-M5)
# --------------------------------------------------------------------------

MIGRATION_RANGE_MARKERS = ("check-migrations-append-only", "--range", "--release-tags", "migration-promotion-gate")


def load_agents_branch_contract():
    """tests/agents_branch_ci_contract.py, for its GitHub branch-filter
    evaluation (`triggers_on_branch`)."""
    path = ROOT / "tests" / "agents_branch_ci_contract.py"
    spec = importlib.util.spec_from_file_location("agents_branch_ci_contract", path)
    require(spec is not None and spec.loader is not None, f"cannot load {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules.setdefault(spec.name, module)
    spec.loader.exec_module(module)
    return module


def release_workflow_has_no_migration_range_step(
    workflow_text: str, workflows: dict[str, str]
) -> None:
    """release.yml checks ancestry and a clean checkout, and runs no migration
    range check; no workflow in `workflows` (name -> text) triggers on a push
    to `agents`."""
    workflow = load(workflow_text)
    ancestry_step_script(workflow)
    for name, job in (workflow.get("jobs") or {}).items():
        for index, step in enumerate(job.get("steps") or []):
            text = f"{step.get('run', '')}\n{step.get('uses', '')}\n{step.get('with', '')}"
            for marker in MIGRATION_RANGE_MARKERS:
                require(
                    marker not in text,
                    f"release.yml job `{name}` step {step.get('name') or index} runs a migration "
                    f"range check (`{marker}`); releases are gated by release-ref ancestry only",
                )
    agents_contract = load_agents_branch_contract()
    for name, text in sorted(workflows.items()):
        parsed = load(text)
        on = parsed.get("on", parsed.get(True))
        require(on is not None, f"{name} has no `on:`")
        require(
            not agents_contract.triggers_on_branch(on, "push", "agents"),
            f"{name} triggers on pushes to `agents`; `agents` has no CI",
        )


def workflow_texts() -> dict[str, str]:
    directory = ROOT / ".github" / "workflows"
    files = sorted([*directory.glob("*.yml"), *directory.glob("*.yaml")])
    require(files, f"no workflows under {directory}")
    return {path.name: path.read_text(encoding="utf-8") for path in files}


def no_range_step_mutations(workflow_text: str, workflows: dict[str, str]) -> int:
    """Each regression `release_workflow_has_no_migration_range_step` exists
    to catch must be rejected."""
    anchor = '        run: scripts/check-release-ref-ancestry.sh --require-clean "${GITHUB_SHA}"\n'
    require(anchor in workflow_text, "mutation source missing: the ancestry step")
    range_step = (
        anchor
        + "\n      - name: Migration range check\n"
        + "        run: python3 scripts/hooks/check-migrations-append-only.py --range origin/dev..HEAD --target origin/dev\n"
    )
    with_range = workflow_text.replace(anchor, range_step, 1)
    pushes_agents = dict(workflows)
    pushes_agents["migration-promotion-gate.yml"] = workflows["migration-promotion-gate.yml"].replace(
        "  merge_group:\n", "  merge_group:\n  push:\n    branches:\n      - agents\n", 1
    )
    require(pushes_agents != workflows, "mutation source missing: the gate's merge_group trigger")
    survivors = []
    for name, case in (
        ("range-step-in-release", lambda: release_workflow_has_no_migration_range_step(with_range, workflows)),
        ("gate-on-agents-push", lambda: release_workflow_has_no_migration_range_step(workflow_text, pushes_agents)),
    ):
        try:
            case()
        except ContractError:
            continue
        survivors.append(name)
    require(not survivors, f"negative mutation(s) were accepted: {survivors}")
    return 2


# --------------------------------------------------------------------------
# Entry points
# --------------------------------------------------------------------------


def release_workflow_checks_ancestry_against_release_refs(
    workflow_text: str, script_text: str
) -> None:
    workflow = load(workflow_text)
    step = ancestry_step_script(workflow)
    check_job_graph(workflow)
    check_ancestry_step(step, script_text)


def release_check_ignores_stale_submodule_worktrees(
    workflow_text: str, script_text: str, normalise_text: str | None
) -> None:
    workflow = load(workflow_text)
    ancestry_step_script(workflow)
    job_scripts = check_job_steps(workflow)
    files = {SCRIPT_PATH: script_text, REFS_PATH: refs_file_text(INTERIM_REFS)}
    if normalise_text is not None:
        files[NORMALISE_PATH] = normalise_text
    # Executed first, so that a workflow without the normalisation fails the
    # way the runner did, not on the shape check below.
    check_stale_submodule_worktree(job_scripts, files)
    require(
        any(NORMALISE_PATH in script for script in job_scripts[:-1]),
        f"`{CHECK_JOB}` must run {NORMALISE_PATH} after its checkout and before the "
        "ancestry step: a persistent runner's reused workspace keeps an earlier "
        "job's submodule worktrees, which the clean-tree check reports",
    )


def mutation_suite(workflow_text: str, script_text: str) -> int:
    """Prove the contract rejects each regression it exists to catch."""

    def mutate(text: str, old: str, new: str) -> str:
        require(old in text, f"mutation source missing: {old!r}")
        return text.replace(old, new, 1)

    check_line = '        run: scripts/check-release-ref-ancestry.sh --require-clean "${GITHUB_SHA}"\n'
    workflow_mutations = {
        "build-job-without-check": mutate(
            workflow_text,
            "    name: Build macOS app\n    needs: release-ref-check\n",
            "    name: Build macOS app\n",
        ),
        "build-job-without-channel": mutate(
            workflow_text,
            "    env:\n      AH_BUILD_CHANNEL: release\n      AZURE_CODE_SIGNING_ENDPOINT:",
            "    env:\n      AZURE_CODE_SIGNING_ENDPOINT:",
        ),
        "workflow-level-channel": mutate(
            workflow_text,
            "env:\n  AH_NIX_ENV_REENTERED: '1'\n",
            "env:\n  AH_BUILD_CHANNEL: release\n  AH_NIX_ENV_REENTERED: '1'\n",
        ),
        "channel-in-run-script": mutate(
            workflow_text,
            "        run: just build-portable-ah\n",
            "        run: AH_BUILD_CHANNEL=release just build-portable-ah\n",
        ),
        "check-without-clean-tree": mutate(
            workflow_text, check_line, check_line.replace(" --require-clean", "")
        ),
        "check-shallow-checkout": mutate(
            workflow_text,
            "          fetch-depth: 0\n          persist-credentials: false\n\n"
            "      # On a persistent runner",
            "          persist-credentials: false\n\n      # On a persistent runner",
        ),
        "check-swallowed": mutate(
            workflow_text, check_line, check_line.replace('"\n', '" || true\n')
        ),
    }
    script_mutations = {
        "script-ignores-ancestry": mutate(
            script_text,
            'if git merge-base --is-ancestor "$resolved" "${tips[$index]}"; then',
            "if true; then",
        ),
        "script-ignores-dirt": mutate(
            script_text, 'if [[ -n "$dirty" ]]; then', "if false; then"
        ),
        "script-skips-unfetched-refs": mutate(
            script_text,
            '    die "release ref ${remote}/${name} is not fetched; fetch all branches (actions/checkout fetch-depth: 0)"',
            "    continue",
        ),
    }
    cases: list[tuple[str, Callable[[], None]]] = [
        (name, lambda m=mutated: release_workflow_checks_ancestry_against_release_refs(m, script_text))
        for name, mutated in workflow_mutations.items()
    ] + [
        (name, lambda m=mutated: release_workflow_checks_ancestry_against_release_refs(workflow_text, m))
        for name, mutated in script_mutations.items()
    ]

    def survived(case: tuple[str, Callable[[], None]]) -> str | None:
        name, check = case
        try:
            check()
        except ContractError:
            return None
        return name

    with ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 1)) as pool:
        survivors = [name for name in pool.map(survived, cases) if name]
    require(not survivors, f"negative mutation(s) were accepted: {survivors}")
    return len(cases)


def stale_submodule_mutations(workflow_text: str, script_text: str, normalise_text: str) -> int:
    """Each regression `release_check_ignores_stale_submodule_worktrees`
    exists to catch must be rejected."""
    normalise_step = (
        "      - name: Drop submodule worktrees left by earlier jobs\n"
        f"        run: {NORMALISE_PATH}\n"
    )
    require(normalise_step in workflow_text, "mutation source missing: the normalisation step")
    # The command line itself, not its mention in the header comment.
    deinit = "\ngit submodule deinit --all --force\n"
    require(deinit in normalise_text, f"mutation source missing: {deinit!r}")
    weakened = script_text.replace("--ignore-submodules=none", "--ignore-submodules=all", 1)
    require(weakened != script_text, "mutation source missing: --ignore-submodules=none")
    without_step = workflow_text.replace(normalise_step, "", 1)
    cases = {
        # The step is gone: the run of 43763516415.
        "no-normalisation-step": (without_step, script_text, normalise_text),
        # The step runs but neither deinitializes nor checks what is left.
        "normalisation-is-a-no-op": (workflow_text, script_text, "#!/usr/bin/env bash\ntrue\n"),
        # The step deinitializes nothing, and only its own guard notices.
        "normalisation-skips-deinit": (
            workflow_text, script_text, normalise_text.replace(deinit, "\ntrue\n", 1)
        ),
        # The clean check ignores submodules instead of the job normalising
        # them, which also hides a moved pin of the release commit.
        "check-ignores-submodules-instead": (without_step, weakened, normalise_text),
        # The same weakening alongside the normalisation.
        "check-ignores-submodules": (workflow_text, weakened, normalise_text),
    }
    survivors = []
    for name, (workflow, script, normalise) in cases.items():
        try:
            release_check_ignores_stale_submodule_worktrees(workflow, script, normalise)
        except ContractError:
            continue
        survivors.append(name)
    require(not survivors, f"negative mutation(s) were accepted: {survivors}")
    return len(cases)


def launcher_workflow_guards_release_builds(workflow_text: str) -> None:
    """cloud-launcher-release.yml: every job that sets AH_BUILD_CHANNEL needs
    the secret-free `release-ref-check` job, whose checkout, ancestry step and
    job graph meet the same rules as release.yml's."""
    workflow = load(workflow_text)
    ancestry_step_script(workflow)
    check_job_steps(workflow)
    jobs = workflow.get("jobs") or {}
    require(
        "secrets." not in str(jobs[CHECK_JOB]),
        f"`{CHECK_JOB}` must hold no secrets: it runs before anything is trusted",
    )
    require(
        CHANNEL_VARIABLE not in (workflow.get("env") or {}),
        f"workflow-level `env:` must not set {CHANNEL_VARIABLE}",
    )
    builders = [n for n, j in jobs.items() if CHANNEL_VARIABLE in (j.get("env") or {})]
    require(builders, f"no job of the launcher workflow sets {CHANNEL_VARIABLE}")
    for name in builders:
        job = jobs[name]
        require(
            CHECK_JOB in needs_of(job) and job["env"][CHANNEL_VARIABLE] == "release",
            f"launcher workflow job `{name}` sets {CHANNEL_VARIABLE} without directly "
            f"needing `{CHECK_JOB}`",
        )
        require(
            job.get("if") == jobs[CHECK_JOB].get("if"),
            f"`{name}` and `{CHECK_JOB}` must run under the same `if:`",
        )


def launcher_workflow_mutations(workflow_text: str) -> int:
    def mutate(old: str, new: str) -> str:
        require(old in workflow_text, f"mutation source missing: {old!r}")
        return workflow_text.replace(old, new, 1)

    cases = {
        "image-job-without-check": mutate("    needs: release-ref-check\n", ""),
        "check-without-full-history": mutate("          fetch-depth: 0\n", ""),
        "check-with-secret": mutate(
            "        run: scripts/deinit-unrequested-submodules.sh\n",
            "        run: scripts/deinit-unrequested-submodules.sh\n        env:\n          T: ${{ secrets.ATTIC_TOKEN }}\n",
        ),
    }
    survivors = []
    for name, text in cases.items():
        try:
            launcher_workflow_guards_release_builds(text)
        except ContractError:
            continue
        survivors.append(name)
    require(not survivors, f"negative mutation(s) were accepted: {survivors}")
    return len(cases)


def main() -> int:
    require(shutil.which("git") is not None, "git is required")
    workflow_text = WORKFLOW.read_text(encoding="utf-8")
    script_text = (ROOT / SCRIPT_PATH).read_text(encoding="utf-8")
    normalise_file = ROOT / NORMALISE_PATH
    normalise_text = normalise_file.read_text(encoding="utf-8") if normalise_file.exists() else None
    release_workflow_checks_ancestry_against_release_refs(workflow_text, script_text)
    check_refs_file(ROOT / SCRIPT_PATH)
    rejected = mutation_suite(workflow_text, script_text)
    print(
        "release_workflow_checks_ancestry_against_release_refs: passed; "
        f"{rejected} negative mutations rejected"
    )
    release_check_ignores_stale_submodule_worktrees(workflow_text, script_text, normalise_text)
    require(normalise_text is not None, f"{NORMALISE_PATH} does not exist")
    assert normalise_text is not None
    rejected = stale_submodule_mutations(workflow_text, script_text, normalise_text)
    print(
        "release_check_ignores_stale_submodule_worktrees: passed; "
        f"{rejected} negative mutations rejected"
    )
    workflows = workflow_texts()
    release_workflow_has_no_migration_range_step(workflow_text, workflows)
    rejected = no_range_step_mutations(workflow_text, workflows)
    print(
        "release_workflow_has_no_migration_range_step: passed; "
        f"{rejected} negative mutations rejected"
    )
    launcher_text = LAUNCHER_WORKFLOW.read_text(encoding="utf-8")
    launcher_workflow_guards_release_builds(launcher_text)
    rejected = launcher_workflow_mutations(launcher_text)
    print(
        "launcher_workflow_guards_release_builds: passed; "
        f"{rejected} negative mutations rejected"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        sys.exit(1)
