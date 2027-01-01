#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Windows CI jobs run once per commit, and a failing type-check fails CI.

A commit's push-triggered Windows CI jobs run once, not once per branch.

The Windows runner pool is small. On 2026-12-17 about 24 jobs were queued for
`[self-hosted, windows, x64]`, the 0.6.29 release dry run's Windows build last
among them after more than two hours (run 50031836611). Part of that queue was
the same commit tested twice: a `-wip` branch and the branch it lands as carry
one sha, and the workflows' concurrency groups are keyed on the ref, so both
ran.

SEC-787 exception, 2026-12-17: each Windows job of the push-triggered Windows
workflows carries a job-level concurrency group. A branch push to a
non-protected ref (a `-wip` or feature branch) is keyed on the commit, so the
later same-commit run cancels the earlier one's job. Every other run gets a
group of its own run, so it is never cancelled and cancels nothing: a tag
push, a pull request, a dispatch, and a push to dev, stable, agents, an
agents-to-dev-<date> stabilisation branch or a pin/* release branch. The
exact groups come from job_group() below. Each names its job literally:
`${{ github.job }}` is null where a concurrency group is evaluated, so a group
built from it is shared by every job of the workflow, and with
cancel-in-progress the jobs of ONE run cancel each other.

The workflow-level group stays keyed on the ref, so a new push to a branch
still cancels that branch's superseded run. Both are checked here.

Checked: every workflow under .github/workflows that a branch push starts
(release.yml's tags-only push is out of scope) with a job on Windows runners
(windows-sandbox-state-hiding.yml, windows-update-tests.yml,
reproos-provider-windows.yml; five jobs). The YAML is parsed with PyYAML's
BaseLoader (so `on:` stays a string key). Each group is also evaluated, as
GitHub's expression rules define it, for a set of event and ref cases, and the
groups within one workflow must differ in every case. Nothing is mocked: the
checks read the repository's workflows.

Also checked: ci.yml's `Type-check the Windows CLI crates` step
(`just check-cli-windows-x64`, in `build-electron-windows`) fails the run when
it fails. `test-rust-windows` is allowed to fail, so this step is what stops a
Unix-only API used outside a `#[cfg(unix)]` item. It must stay the only step
that runs the recipe, its command must be exactly the recipe, neither it nor
its job may carry `continue-on-error`, the step carries no `if:`, and the job
carries exactly the same-repository condition (it runs for a pull request only
when the pull request's branch is in this repository), character for
character; a missing or any other condition on the job is refused. The job
may not carry `needs:` (it would be skipped with a skipped job, and a skipped
job fails nothing) or `strategy:` (the matrix would then decide whether and how
often it runs). The step's shell must be exactly `bash`, which GitHub runs with
`-eo pipefail`: a custom shell command can discard the exit status, and without
`shell:` a changed default would decide. Each of
those regressions is applied to the real workflow text and must be refused.
"""

from __future__ import annotations

import ast
import re
import sys
import traceback
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github/workflows"
CONDITION = (
    "(github.event_name == 'push' && startsWith(github.ref, 'refs/heads/') "
    "&& github.ref != 'refs/heads/dev' && github.ref != 'refs/heads/stable' "
    "&& github.ref != 'refs/heads/agents' && !startsWith(github.ref, 'refs/heads/agents-to-dev-') "
    "&& !startsWith(github.ref, 'refs/heads/pin/'))"
)
REF_GROUP = "${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}"
EXPECTED = {
    "runner-facts.yml": {"windows"},
    "windows-sandbox-state-hiding.yml": {"state-hiding", "ah-cli-check"},
    "windows-update-tests.yml": {"verdict-parity", "msi-update-e2e"},
    "reproos-provider-windows.yml": {"windows-x64"},
}
TYPE_CHECK_JOB = "build-electron-windows"
TYPE_CHECK_STEP = "Type-check the Windows CLI crates"
TYPE_CHECK_RECIPE = "check-cli-windows-x64"
TYPE_CHECK_RUN = f"dev-exec just {TYPE_CHECK_RECIPE}"
TYPE_CHECK_SHELL = "bash"
# Keys that let the job or the step be skipped, or fail without failing the run.
FORBIDDEN_KEYS = {"job": ("continue-on-error", "needs", "strategy"), "step": ("continue-on-error", "if")}
# The one condition the type-check job carries, compared character for character with its `if:` as BaseLoader reads it.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
)
SHA = "0123456789abcdef0123456789abcdef01234567"
RUN_ID = "50031836611"
# (event, ref) -> whether the run joins the per-commit group ("sha") or a group
# of its own ("run").
CASES = [
    ("push", "refs/heads/feature-a-wip", "sha"),
    ("push", "refs/heads/feature-a", "sha"),
    ("push", "refs/heads/dev", "run"),
    ("push", "refs/heads/stable", "run"),
    ("push", "refs/heads/agents", "run"),
    ("push", "refs/heads/agents-to-dev-2026-12-17", "run"),
    ("push", "refs/heads/pin/0.6.29", "run"),
    ("push", "refs/tags/v0.6.29", "run"),
    ("pull_request", "refs/pull/195/merge", "run"),
    ("workflow_dispatch", "refs/heads/feature-a", "run"),
]


def job_group(job: str) -> str:
    """The exact group the contract requires of Windows job `job`."""
    return ("${{ github.workflow }}-" + job + "-${{ " + CONDITION
            + " && format('sha-{0}', github.sha) || format('run-{0}', github.run_id) }}")


# GitHub expressions are evaluated here WITHOUT eval(): each expression is
# rewritten token by token into Python syntax, parsed with
# ast.parse(mode="eval"), and walked by a whitelist. Only boolean
# and/or/not, ==/!=, string constants, names looked up in a fixed context, and
# calls to startsWith and format (implemented below) are allowed. Any other
# node, such as an attribute, a subscript or a call to anything else, is
# refused. Pre-commit runs this test on whatever workflow text a branch
# carries, so nothing from that text is ever executed.
# https://docs.github.com/en/actions/reference/workflows-and-actions/expressions
TOKEN = re.compile(r"\s*(?:(?P<str>'[^']*')|(?P<op>==|!=|&&|\|\||!|\(|\)|,)|(?P<name>[A-Za-z_][A-Za-z0-9_.]*))")
FUNCTIONS = {"startsWith", "format"}


def to_python(expr: str) -> str:
    """Rewrite one expression's tokens into Python syntax for ast.parse."""
    out, pos = [], 0
    while pos < len(expr):
        match = TOKEN.match(expr, pos)
        if not match or match.end() == pos:
            if expr[pos:].strip() == "":
                break
            raise ValueError(f"unsupported syntax at {expr[pos:pos + 30]!r}")
        pos = match.end()
        if match.group("str") is not None:
            out.append(repr(match.group("str")[1:-1]))
        elif match.group("op"):
            out.append({"&&": " and ", "||": " or ", "!": " not "}.get(match.group("op"), match.group("op")))
        else:
            # github.ref -> github__ref: a plain Name, looked up in the context.
            out.append(match.group("name").replace(".", "__"))
    return "".join(out)


def walk(node: ast.AST, context: dict[str, str]) -> str | bool:
    """Evaluate a whitelisted expression tree; refuse every other node."""
    if isinstance(node, ast.Expression):
        return walk(node.body, context)
    if isinstance(node, ast.BoolOp) and isinstance(node.op, (ast.And, ast.Or)):
        # GitHub's && and || yield an operand, like Python's and/or.
        value: str | bool = ""
        for operand in node.values:
            value = walk(operand, context)
            if isinstance(node.op, ast.And) and not value:
                return value
            if isinstance(node.op, ast.Or) and value:
                return value
        return value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
        return not walk(node.operand, context)
    if isinstance(node, ast.Compare) and len(node.ops) == 1 and isinstance(node.ops[0], (ast.Eq, ast.NotEq)):
        # GitHub compares strings case-insensitively.
        left = str(walk(node.left, context)).casefold()
        right = str(walk(node.comparators[0], context)).casefold()
        return (left == right) if isinstance(node.ops[0], ast.Eq) else (left != right)
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Name) and not node.id.startswith("_"):
        if node.id not in context:
            raise ValueError(f"unknown name {node.id!r}")
        return context[node.id]
    if (isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in FUNCTIONS
            and not node.keywords):
        args = [str(walk(arg, context)) for arg in node.args]
        if node.func.id == "startsWith" and len(args) == 2:
            return args[0].casefold().startswith(args[1].casefold())
        if node.func.id == "format" and args:
            text = args[0]
            for index, arg in enumerate(args[1:]):
                text = text.replace("{" + str(index) + "}", arg)
            return text
    raise ValueError(f"refused expression node {type(node).__name__}")


def evaluate(template: str, event: str, ref: str) -> str:
    """Render a concurrency group for one event, as GitHub would."""
    # github.job is null where a concurrency group is evaluated (outside the
    # job's steps); null renders as the empty string.
    context = {"github__workflow": "Windows updater", "github__job": "", "github__event_name": event,
               "github__ref": ref, "github__sha": SHA, "github__run_id": RUN_ID,
               "github__event__pull_request__number": "195" if event == "pull_request" else ""}

    def render(match: re.Match) -> str:
        value = walk(ast.parse(to_python(match.group(1)), mode="eval"), context)
        return value if isinstance(value, str) else str(value).lower()

    return re.sub(r"\$\{\{(.*?)\}\}", render, template)


def on_windows(job: dict) -> bool:
    runs_on = job.get("runs-on", "")
    labels = runs_on if isinstance(runs_on, list) else [runs_on]
    return any("windows" in label.lower() or "eph-win" in label.lower() for label in labels)


def pushed_by_branch(triggers) -> bool:
    """Whether a branch push starts the workflow. A tags-only push trigger
    (release.yml: `v*`) is out of scope: a tag is not pushed as a -wip and a
    landed branch."""
    if triggers == "push" or (isinstance(triggers, list) and "push" in triggers):
        return True
    if not isinstance(triggers, dict) or "push" not in triggers:
        return False
    push = triggers["push"]
    if not isinstance(push, dict):
        return True
    return not (("tags" in push or "tags-ignore" in push) and "branches" not in push and "branches-ignore" not in push)


def push_triggered_windows_jobs() -> dict[str, dict[str, dict]]:
    found: dict[str, dict[str, dict]] = {}
    for path in sorted(WORKFLOWS.glob("*.y*ml")):
        workflow = yaml.load(path.read_text(), Loader=yaml.BaseLoader)
        if not pushed_by_branch(workflow.get("on", {})):
            continue
        jobs = {name: job for name, job in workflow.get("jobs", {}).items() if on_windows(job)}
        if jobs:
            found[path.name] = {"workflow": workflow, "jobs": jobs}
    return found


def every_push_triggered_windows_job_runs_once_per_commit() -> None:
    found = push_triggered_windows_jobs()
    # Anti-vacuity: the detection must find exactly the known workflows and jobs;
    # a new one fails here until it is added (and given its group).
    got = {name: set(entry["jobs"]) for name, entry in found.items()}
    assert got == EXPECTED, f"push-triggered Windows jobs changed: found {got}, expected {EXPECTED}"
    wrong = []
    for name, entry in found.items():
        top = entry["workflow"].get("concurrency", {})
        if top.get("group") != REF_GROUP or top.get("cancel-in-progress") != "true":
            wrong.append(f"{name}: the workflow-level group is no longer the per-ref one ({top})")
        for job_name, job in entry["jobs"].items():
            concurrency = job.get("concurrency")
            if not isinstance(concurrency, dict):
                wrong.append(f"{name}:{job_name}: no job-level concurrency group")
                continue
            if concurrency.get("group") != job_group(job_name):
                wrong.append(f"{name}:{job_name}: job group is {concurrency.get('group')!r}, "
                             f"not {job_group(job_name)!r}")
            for event, ref, want in CASES:
                try:
                    got_group = evaluate(concurrency.get("group", ""), event, ref)
                except (ValueError, SyntaxError) as err:
                    wrong.append(f"{name}:{job_name}: cannot evaluate the group: {err}")
                    break
                kind = "sha" if got_group.endswith(f"sha-{SHA}") else "run" if got_group.endswith(f"run-{RUN_ID}") else "?"
                if kind != want:
                    wrong.append(f"{name}:{job_name}: a {event} to {ref} gets group {got_group!r}; want the {want} group")
            if concurrency.get("cancel-in-progress") != "true":
                wrong.append(f"{name}:{job_name}: cancel-in-progress is not true")
        # Within one workflow, no two jobs may share a group in any case: a
        # shared group with cancel-in-progress cancels a job of the same run.
        for event, ref, _ in CASES:
            groups: dict[str, list[str]] = {}
            for job_name, job in entry["jobs"].items():
                concurrency = job.get("concurrency")
                if isinstance(concurrency, dict):
                    try:
                        groups.setdefault(evaluate(concurrency.get("group", ""), event, ref), []).append(job_name)
                    except (ValueError, SyntaxError):
                        pass
            for group, jobs in groups.items():
                if len(jobs) > 1:
                    wrong.append(f"{name}: jobs {sorted(jobs)} share group {group!r} on a {event} to {ref}, "
                                 "so they cancel each other within one run")
    assert not wrong, "the same commit's Windows jobs can run twice, or cancel each other:\n  " + "\n  ".join(wrong)


def the_expression_walker_refuses_what_it_does_not_list() -> None:
    """Attributes, subscripts, other calls, lambdas, private names and other operators are refused."""
    context = {"github__ref": "refs/heads/x", "github__sha": SHA, "_secret": "s"}
    for source in ("github__ref.__class__", "github__ref[0]", "__import__('os')", "(lambda: 1)()",
                   "_secret", "startsWith(github__ref, 'refs/', x='y')", "github__ref + github__sha",
                   "'a' < 'b'"):
        try:
            walk(ast.parse(source, mode="eval"), context)
        except ValueError:
            continue
        raise AssertionError(f"the walker evaluated a non-whitelisted expression: {source!r}")
    # A refused construct in a workflow's own text surfaces as a refusal, too.
    try:
        evaluate("${{ github.ref.__class__ }}", "push", "refs/heads/x")
    except ValueError:
        pass
    else:
        raise AssertionError("evaluate() accepted a dunder attribute in a workflow expression")


def type_check_violations(text: str) -> list[str]:
    """Why a failing Windows type-check would not fail ci.yml, given its text."""
    jobs = yaml.load(text, Loader=yaml.BaseLoader)["jobs"]
    found = [(name, job, step) for name, job in jobs.items() for step in job.get("steps", [])
             if re.search(rf"(?<![\w-]){TYPE_CHECK_RECIPE}(?![\w-])", step.get("run", ""))]
    where = [name for name, _, _ in found]
    if where != [TYPE_CHECK_JOB]:
        return [f"want exactly one step running {TYPE_CHECK_RECIPE}, in {TYPE_CHECK_JOB}; found it in {where}"]
    _, job, step = found[0]
    wrong = [f"the {kind} has {key}: {node[key]}" for kind, node in (("job", job), ("step", step))
             for key in FORBIDDEN_KEYS[kind] if key in node]
    if job.get("if") != SAME_REPOSITORY:
        wrong.append(f"the job's if is not exactly the same-repository condition: {job.get('if')!r}")
    if step["run"].strip() != TYPE_CHECK_RUN:
        wrong.append(f"the command is {step['run']!r}, not {TYPE_CHECK_RUN!r}")
    if step.get("shell") != TYPE_CHECK_SHELL:
        wrong.append(f"the shell is {step.get('shell')!r}, not {TYPE_CHECK_SHELL!r}")
    return wrong


def a_failing_windows_type_check_fails_ci() -> None:
    wrong = type_check_violations((WORKFLOWS / "ci.yml").read_text())
    assert not wrong, "a failing Windows type-check would not fail CI:\n  " + "\n  ".join(wrong)


def the_type_check_contract_refuses_each_regression() -> None:
    text = (WORKFLOWS / "ci.yml").read_text()
    job = f"  {TYPE_CHECK_JOB}:\n"
    job_if = f"{job}    if: {SAME_REPOSITORY}\n"
    step = f"      - name: {TYPE_CHECK_STEP}\n"
    shell = f"{step}        shell: {TYPE_CHECK_SHELL}\n"
    run = f"        run: {TYPE_CHECK_RUN}\n"
    # (text to replace, replacement, what the refusal must say)
    for old, new, refusal in (
        (job, job + "    continue-on-error: true\n", "the job has continue-on-error"),
        (job_if, job + "    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo.owner.login"
         " == github.repository_owner\n", "the job's if is not exactly the same-repository condition"),
        (job_if, job, "the job's if is not exactly the same-repository condition"),
        (job_if, job + f"    if: ({SAME_REPOSITORY}) && (github.run_attempt == '1')\n",
         "the job's if is not exactly the same-repository condition"),
        (job, job + "    needs: [changes]\n", "the job has needs"),
        (job, job + "    strategy:\n      matrix:\n        arch: ${{ fromJSON(vars.WINDOWS_ARCHES) }}\n",
         "the job has strategy"),
        (step, step + "        continue-on-error: true\n", "the step has continue-on-error"),
        (step, step + "        if: github.event_name == 'merge_group'\n", "the step has if"),
        (shell, step + "        shell: bash -c '. {0} || true'\n", "the shell is"),
        (shell, step, "the shell is None"),
        (run, run.replace(TYPE_CHECK_RUN, f"{TYPE_CHECK_RUN} || true"), "the command is"),
        (run, run.replace(TYPE_CHECK_RUN, "true"), "want exactly one step"),
    ):
        assert text.count(old) == 1, f"{old!r} occurs {text.count(old)} times in ci.yml, want 1"
        wrong = type_check_violations(text.replace(old, new))
        assert any(problem.startswith(refusal) for problem in wrong), f"{new!r} was not refused: {wrong}"


def main() -> int:
    failed = 0
    for case in (every_push_triggered_windows_job_runs_once_per_commit,
                 the_expression_walker_refuses_what_it_does_not_list,
                 a_failing_windows_type_check_fails_ci,
                 the_type_check_contract_refuses_each_regression):
        try:
            case()
        except Exception:
            failed += 1
            traceback.print_exc()
            print(f"FAIL {case.__name__}")
        else:
            print(f"PASS {case.__name__}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
