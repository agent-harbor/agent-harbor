#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A commit's push-triggered Windows CI jobs run once, not once per branch.

The Windows runner pool is two GARM runners. On 2026-12-17 about 24 jobs were
queued for `[self-hosted, windows, x64]`, the 0.6.29 release dry run's Windows
build last among them after more than two hours (run 50031836611). Part of the
queue was the same commit tested twice: a `-wip` push and its landed branch
carry one sha (fbal-feed-wip / fbal-feed at a965c7cac4, ux-tui-storybook-wip /
ux-tui-storybook at a9713123ab), and the workflows' concurrency groups are
keyed on the ref, so both ran.

SEC-787 exception (audit-mgr, 2026-12-17): each Windows job of the
push-triggered Windows workflows carries a job-level concurrency group keyed
on the commit for a branch push to a non-protected ref (a -wip or feature
branch), which cancels the earlier same-commit run of that job. Every other
run (a tag push, a pull request, a dispatch, a push to dev, stable, agents, an
agents-to-dev-<date> stabilisation branch or a pin/* release snapshot) is in a
group of its own run, so a protected branch's job is never the cancelled side (Promotions Campaign
Charter, operator 2026-12-17). The exact group is JOB_GROUP below.

The workflow-level group stays keyed on the ref, so a new push to a branch
still cancels that branch's superseded run. Both are checked here.

Checked: every workflow under .github/workflows that a branch push starts
(release.yml's tags-only push is out of scope) with a job on Windows runners (windows-sandbox-state-hiding.yml,
windows-update-tests.yml, reproos-provider-windows.yml; five jobs). The YAML is
parsed with PyYAML's BaseLoader (so `on:` stays a string key). Nothing is
mocked: the checks read the repository's workflows.
"""

from __future__ import annotations

import re
import sys
import traceback
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github/workflows"
# Only a BRANCH push to a non-protected ref joins the per-commit group. A tag
# push (also event `push`), a pull request, a dispatch, and a push to dev,
# stable, agents, an agents-to-dev-<date> stabilisation branch (branching
# policy) or a pin/* release snapshot get a group of their own run, so this
# group never cancels them, nor lets them cancel anything (Promotions Campaign
# Charter, operator 2026-12-17: "Never cancel CI ... on agents, dev or a
# stabilisation branch").
JOB_GROUP = (
    "${{ github.workflow }}-${{ github.job }}-${{ "
    "(github.event_name == 'push' && startsWith(github.ref, 'refs/heads/') "
    "&& github.ref != 'refs/heads/dev' && github.ref != 'refs/heads/stable' "
    "&& github.ref != 'refs/heads/agents' && !startsWith(github.ref, 'refs/heads/agents-to-dev-') "
    "&& !startsWith(github.ref, 'refs/heads/pin/')) "
    "&& format('sha-{0}', github.sha) || format('run-{0}', github.run_id) }}"
)
SHA = "0123456789abcdef0123456789abcdef01234567"
RUN_ID = "50031836611"
# (event, ref) -> whether the run joins the per-commit group ("sha") or a group
# of its own ("run").
CASES = [
    ("push", "refs/heads/fbal-feed-wip", "sha"),
    ("push", "refs/heads/fbal-feed", "sha"),
    ("push", "refs/heads/dev", "run"),
    ("push", "refs/heads/stable", "run"),
    ("push", "refs/heads/agents", "run"),
    ("push", "refs/heads/agents-to-dev-2026-12-17", "run"),
    ("push", "refs/heads/pin/0.6.29", "run"),
    ("push", "refs/tags/v0.6.29", "run"),
    ("pull_request", "refs/pull/195/merge", "run"),
    ("workflow_dispatch", "refs/heads/fbal-feed", "run"),
]

REF_GROUP = "${{ github.workflow }}-${{ github.event.pull_request.number || github.ref }}"
EXPECTED = {
    "windows-sandbox-state-hiding.yml": {"state-hiding", "ah-cli-check"},
    "windows-update-tests.yml": {"verdict-parity", "msi-update-e2e"},
    "reproos-provider-windows.yml": {"windows-x64"},
}


TOKEN = re.compile(r"\s*(?:(?P<str>'[^']*')|(?P<op>==|!=|&&|\|\||!|\(|\)|,)|(?P<name>[A-Za-z_][A-Za-z0-9_.]*))")


def evaluate(template: str, event: str, ref: str) -> str:
    """Render a concurrency group for one event, as GitHub would.

    Each `${{ }}` expression is translated token by token into Python with the
    same value semantics as GitHub's: `&&`/`||` yield an operand, like
    Python's `and`/`or`. It supports the subset the group uses (string
    literals, github.* context, ==, !=, !, startsWith, format) and refuses
    anything else, so a change to the group's form fails here, not silently.
    https://docs.github.com/en/actions/reference/workflows-and-actions/expressions
    """
    context = {"github.workflow": "Windows updater", "github.job": "job", "github.event_name": event,
               "github.ref": ref, "github.sha": SHA, "github.run_id": RUN_ID,
               "github.event.pull_request.number": "195" if event == "pull_request" else ""}

    def translate(expr: str) -> str:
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
                word = match.group("name")
                if word == "startsWith":
                    out.append("_starts")
                elif word == "format":
                    out.append("_format")
                elif word in context:
                    out.append(repr(context[word]))
                else:
                    raise ValueError(f"unsupported name {word!r}")
        return "".join(out)

    def render(match: re.Match) -> str:
        value = eval(translate(match.group(1)), {"__builtins__": {}},  # noqa: S307 - translated subset only
                     {"_starts": lambda a, b: a.startswith(b), "_format": lambda f, *a: f.format(*a)})
        return str(value)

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
    # a new one fails here until it is added (and given the group).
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
            if concurrency.get("group") != JOB_GROUP:
                wrong.append(f"{name}:{job_name}: job group is {concurrency.get('group')!r}, not {JOB_GROUP!r}")
            for event, ref, want in CASES:
                try:
                    got_group = evaluate(concurrency.get("group", ""), event, ref)
                except ValueError as err:
                    wrong.append(f"{name}:{job_name}: cannot evaluate the group: {err}")
                    break
                kind = "sha" if got_group.endswith(f"sha-{SHA}") else "run" if got_group.endswith(f"run-{RUN_ID}") else "?"
                if kind != want:
                    wrong.append(f"{name}:{job_name}: a {event} to {ref} gets group {got_group!r}; want the {want} group")
            if concurrency.get("cancel-in-progress") != "true":
                wrong.append(f"{name}:{job_name}: cancel-in-progress is not true")
    assert not wrong, "the same commit's Windows jobs can run twice:\n  " + "\n  ".join(wrong)


def main() -> int:
    try:
        every_push_triggered_windows_job_runs_once_per_commit()
    except Exception:
        traceback.print_exc()
        print("FAIL every_push_triggered_windows_job_runs_once_per_commit")
        return 1
    print("PASS every_push_triggered_windows_job_runs_once_per_commit")
    return 0


if __name__ == "__main__":
    sys.exit(main())
