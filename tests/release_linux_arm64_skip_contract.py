#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""A release can ship without Linux arm64 when the repository says so.

`publish` and `build-and-upload-repos` require the two Linux arm64 jobs
("Build portable Linux binaries (aarch64)" and "Build Electron Linux
(arm64)"). When no `eph-linux-arm64` runner exists, those jobs never start,
and nothing is published. SEC-787 exception, 2026-12-17: the repository
variable RELEASE_SKIP_LINUX_ARM64 skips them. It is a variable, not a
dispatch input, because a release is started by a tag push, which has no
inputs.

Checked here, by evaluating release.yml's own conditions (GitHub's
expression rules, through a whitelist walker; nothing is eval()'d):

1. With RELEASE_SKIP_LINUX_ARM64 unset, both arm64 jobs run, and `publish`
   and `build-and-upload-repos` still require each of them to succeed:
   a skipped or failed arm64 job stops them.
2. With RELEASE_SKIP_LINUX_ARM64 = 'true', both arm64 jobs are skipped, and
   `publish` and `build-and-upload-repos` accept exactly that: a skipped
   arm64 job passes, a failed one still stops them.
3. publish's two arm64 download steps run only when their job succeeded, so
   a skipped job's missing artifact cannot fail the publish.
4. Windows arm64 is best-effort, but `publish` waits for it to end. Its
   "Set up the Reprobuild dev environment" step, where `repro exec` can hang
   (metacraft-github-actions issues/2026-12-17-on-eph-win-arm64-the-setup-dev-env-repro-exec-witness-never-returns.md),
   carries a timeout of its own (arm64 120 min; x64 180 min, because its
   setup took 68-117 min in healthy runs), so a stall ends there, not at the
   job's 18-hour limit.
5. Every job that needs a Linux arm64 job, directly or through other jobs,
   has a status function (always() or cancelled()) in its `if:`. Without
   one, GitHub adds success(), which is false when a need was skipped, so
   the job would be skipped silently and nothing would publish.

The YAML is parsed with PyYAML's BaseLoader (so `on:` stays a string key).
Nothing is mocked: the checks read the repository's release.yml.
"""

from __future__ import annotations

import ast
import re
import sys
import traceback
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
RELEASE = ROOT / ".github/workflows/release.yml"
ARM64 = ("build-portable-linux-aarch64", "build-electron-linux-arm64")
# Each gated job and the Linux arm64 jobs it requires (build-and-upload-repos
# publishes the Electron arm64 packages only; the aarch64 tarball goes out
# with publish).
GATED = {
    "publish": ARM64,
    "build-and-upload-repos": ("build-electron-linux-arm64",),
}
DOWNLOADS = {
    "Download Electron Linux arm64 artifacts": "build-electron-linux-arm64",
    "Download portable Linux binaries (aarch64)": "build-portable-linux-aarch64",
}
WINDOWS_ARM64 = "build-windows-arm64"
# publish waits for both Windows jobs to end; both setup steps are bounded.
# The setup step's bound per Windows job. x64 is required for publish and its
# setup is slow on every run (68-117 min observed 2026-11-25..11-27, about 45
# min of it a silent `repro exec` pre-phase on an ephemeral VM with no shared
# repro cache), so its bound leaves room above that. arm64 is best-effort.
SETUP_TIMEOUTS = {"build-windows-x64": 180, WINDOWS_ARM64: 120}
WINDOWS_JOBS = tuple(SETUP_TIMEOUTS)
SETUP_STEP = "Set up the Reprobuild dev environment"

# GitHub expressions are evaluated WITHOUT eval(): each one is rewritten into
# Python syntax (every context path becomes a placeholder Name), parsed with
# ast.parse(mode="eval"), and walked by a whitelist: and/or/not, ==/!=,
# string constants, the placeholder Names and calls to always(), cancelled(),
# success() and startsWith(). Anything else is refused.
# https://docs.github.com/en/actions/reference/workflows-and-actions/expressions
TOKEN = re.compile(r"\s*(?:(?P<str>'[^']*')|(?P<op>==|!=|&&|\|\||!|\(|\)|,)|(?P<name>[A-Za-z_][A-Za-z0-9_.-]*))")
FUNCTIONS = {"always", "cancelled", "success", "startsWith"}


def to_python(expr: str) -> tuple[str, dict[str, str]]:
    """Python syntax for `expr`, and the placeholder Name of each context path."""
    out, names, pos = [], {}, 0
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
        elif match.group("name") in FUNCTIONS:
            out.append(match.group("name"))
        else:
            placeholder = f"ctx{len(names)}"
            names[placeholder] = match.group("name")
            out.append(placeholder)
    # Stripped: a leading `!` becomes " not ", which Python reads as an indent.
    return "".join(out).strip(), names


def walk(node: ast.AST, values: dict[str, str]) -> str | bool:
    """Evaluate a whitelisted expression tree; refuse every other node."""
    if isinstance(node, ast.Expression):
        return walk(node.body, values)
    if isinstance(node, ast.BoolOp) and isinstance(node.op, (ast.And, ast.Or)):
        value: str | bool = ""
        for operand in node.values:
            value = walk(operand, values)
            if isinstance(node.op, ast.And) and not value:
                return value
            if isinstance(node.op, ast.Or) and value:
                return value
        return value
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
        return not walk(node.operand, values)
    if isinstance(node, ast.Compare) and len(node.ops) == 1 and isinstance(node.ops[0], (ast.Eq, ast.NotEq)):
        left = str(walk(node.left, values)).casefold()
        right = str(walk(node.comparators[0], values)).casefold()
        return (left == right) if isinstance(node.ops[0], ast.Eq) else (left != right)
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.Name) and node.id in values:
        return values[node.id]
    if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id in FUNCTIONS \
            and not node.keywords:
        if node.func.id in ("always",) and not node.args:
            return True
        if node.func.id == "cancelled" and not node.args:
            return values.get("cancelled()", "") == "true"
        if node.func.id == "success" and not node.args:
            return all(v == "success" for k, v in values.items() if k.endswith(".result"))
        if node.func.id == "startsWith" and len(node.args) == 2:
            a, b = (str(walk(arg, values)) for arg in node.args)
            return a.casefold().startswith(b.casefold())
    raise ValueError(f"refused expression node {type(node).__name__}")


def holds(condition: str, context: dict[str, str]) -> bool:
    """Whether a job or step `if:` holds in `context` (context paths -> values)."""
    text = condition.strip()
    if text.startswith("${{") and text.endswith("}}"):
        text = text[3:-2]
    source, names = to_python(text)
    values = {}
    for placeholder, path in names.items():
        if path not in context:
            raise ValueError(f"the test gives no value for {path!r}")
        values[placeholder] = context[path]
    values.update({path: value for path, value in context.items() if path.endswith(".result") or path == "cancelled()"})
    return bool(walk(ast.parse(source, mode="eval"), values))


def jobs() -> dict:
    return yaml.load(RELEASE.read_text(), Loader=yaml.BaseLoader)["jobs"]


def release_context(skip: str, results: dict[str, str]) -> dict[str, str]:
    """A real tag-push release: no inputs, every other job succeeded."""
    context = {
        "vars.RELEASE_SKIP_LINUX_ARM64": skip,
        "vars.ENABLE_PUBLIC_RELEASE": "",
        "vars.CI_RUNNER_MODE": "",
        "inputs.dry_run": "",
        "inputs.republish_tag": "",
        "github.ref": "refs/tags/v0.6.29",
        "github.event_name": "push",
    }
    for name in jobs():
        context[f"needs.{name}.result"] = results.get(name, "success")
    return context


def the_arm64_jobs_run_unless_the_variable_skips_them() -> None:
    all_jobs = jobs()
    for name in ARM64:
        condition = all_jobs[name].get("if")
        assert condition, f"{name} has no `if:`, so nothing can skip it"
        assert "inputs." not in condition, f"{name}'s `if:` reads an input, which a tag push does not have"
        assert holds(condition, release_context("", {})), f"{name} is skipped with the variable unset"
        assert holds(condition, release_context("false", {})), f"{name} is skipped with the variable 'false'"
        assert not holds(condition, release_context("true", {})), f"{name} still runs with the variable 'true'"


def publishing_accepts_a_skipped_arm64_job_only_when_the_variable_says_so() -> None:
    all_jobs = jobs()
    for gate, required in GATED.items():
        condition = all_jobs[gate]["if"]
        assert holds(condition, release_context("", {})), f"{gate} does not run when everything succeeded"
        for job in required:
            for result in ("skipped", "failure", "cancelled"):
                assert not holds(condition, release_context("", {job: result})), \
                    f"{gate} runs with {job} {result} and the variable unset"
            assert holds(condition, release_context("true", dict.fromkeys(ARM64, "skipped"))), \
                f"{gate} does not run with the arm64 jobs skipped by the variable"
            for result in ("failure", "cancelled"):
                assert not holds(condition, release_context("true", {job: result})), \
                    f"{gate} runs with {job} {result} even though the variable only excuses a skip"


def publish_downloads_arm64_artifacts_only_when_they_were_built() -> None:
    steps = {s.get("name"): s for s in jobs()["publish"].get("steps", [])}
    for name, job in DOWNLOADS.items():
        assert name in steps, f"publish has no step {name!r}"
        condition = steps[name].get("if", "")
        assert condition, f"publish step {name!r} runs even when {job} was skipped"
        assert not holds(condition, release_context("true", {job: "skipped"})), \
            f"publish step {name!r} runs when {job} was skipped"
        assert holds(condition, release_context("", {})), f"publish step {name!r} does not run when {job} succeeded"


def windows_arm64_setup_cannot_hold_publish_for_hours() -> None:
    for job in WINDOWS_JOBS:
        steps = [s for s in jobs()[job].get("steps", []) if s.get("name") == SETUP_STEP]
        assert len(steps) == 1, f"expected one {SETUP_STEP!r} step in {job}, found {len(steps)}"
        timeout = steps[0].get("timeout-minutes")
        assert timeout == str(SETUP_TIMEOUTS[job]), \
            f"{job}'s {SETUP_STEP!r} step has timeout-minutes {timeout!r}, not {SETUP_TIMEOUTS[job]}"


# The jobs that need a Linux arm64 job, directly or transitively, at the time
# of writing. Anti-vacuity: the dependency walk must find at least these.
KNOWN_DEPENDENTS = {
    "publish", "build-and-upload-repos", "release-fleet-names-gate", "deploy-install-script",
    "stage-homebrew-tap-release-assets", "stage-windows-dry-run", "dry-run-summary",
    "nixpkgs-package-bump", "public-channels-gate",
}


def dependents_run_when_an_arm64_job_is_skipped() -> None:
    all_jobs = jobs()

    def needs(name: str) -> list[str]:
        value = all_jobs[name].get("needs", [])
        return [value] if isinstance(value, str) else list(value)

    found: set[str] = set()
    changed = True
    while changed:
        changed = False
        for name in all_jobs:
            if name not in found and name not in ARM64 and any(n in ARM64 or n in found for n in needs(name)):
                found.add(name)
                changed = True
    assert KNOWN_DEPENDENTS <= found, f"the dependency walk missed {sorted(KNOWN_DEPENDENTS - found)}"
    silent = [name for name in sorted(found)
              if not re.search(r"\b(always|cancelled)\(\)", str(all_jobs[name].get("if", "")))]
    assert not silent, ("jobs that need a Linux arm64 job but have no status function in `if:`, so a "
                        f"skipped arm64 job skips them silently: {silent}")


def the_expression_walker_refuses_what_it_does_not_list() -> None:
    for source in ("ctx0.__class__", "ctx0[0]", "__import__('os')", "(lambda: 1)()", "ctx0 + ctx0", "'a' < 'b'",
                   "startsWith(ctx0, 'x', y='z')", "unknown"):
        try:
            walk(ast.parse(source, mode="eval"), {"ctx0": "x"})
        except ValueError:
            continue
        raise AssertionError(f"the walker evaluated a non-whitelisted expression: {source!r}")


def main() -> int:
    failed = 0
    for case in (the_arm64_jobs_run_unless_the_variable_skips_them,
                 publishing_accepts_a_skipped_arm64_job_only_when_the_variable_says_so,
                 publish_downloads_arm64_artifacts_only_when_they_were_built,
                 windows_arm64_setup_cannot_hold_publish_for_hours,
                 dependents_run_when_an_arm64_job_is_skipped,
                 the_expression_walker_refuses_what_it_does_not_list):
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
