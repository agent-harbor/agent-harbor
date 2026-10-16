#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""CI runs on `agents`, and the Linux integration suites run where their capabilities are.

Work lands on `agents` directly and reaches `dev` through a periodic promotion
PR, but every required workflow was triggered by `dev` alone, so a regression
on `agents` was first seen on promotion day, by whoever ran the promotion
(issues/2026-10-15-no-workflow-runs-on-the-agents-branch-so-it-accumulates-
breakage-invisibly.org). The required Rust gate also runs `--lib` only, so the
ah-cli session-reporting, daemon and sandbox integration suites under
crates/*/tests ran in no workflow at all.

This contract pins both halves: the three gate workflows trigger on `agents`
(pushes and pull requests) with the cheap always-on set kept on push, and the
integration suites run in the job whose runner provides what they need -- the
generic Linux shard for the suites that need only the `ah` binary, the
sandbox-isolation guest (user namespaces, cgroup delegation, user bus) for
the sandboxed ones -- while the ZFS-only tests are listed by name instead of
failing or vanishing. Parse Actions YAML and Just's recipe AST; no Cargo
build, network service or mutable baseline is needed here.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import sys

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"

# Expensive, non-gate jobs that stay on the promotion PR and the merge queue.
# Running them on every `agents` push would triple the load on a runner fleet
# that already sees shard starvation; the Rust and lint gates are what catch
# the "fails on agents" class of breakage.
PUSH_GATED_JOBS = (
    "webui",
    "editor-support-benchmarks",
    "choose-windows-runner",
    "cache-substitution-windows",
    "build-linux-packages",
    "commitlint",
)
PUSH_GATE = "github.event_name != 'push'"
# The always-on set: these must not be conditioned on the event at all.
ALWAYS_ON_JOBS = ("lint", "test-matrix", "test", "commercial-platform-pg", "sandbox-isolation", "typescript")

CONTRACT_STEP = "Verify agents-branch CI coverage"
CONTRACT_RUN = "just test-agents-branch-ci-contract"

HOSTED_STEP = "Run Linux ah-cli integration suites"
HOSTED_IF = "matrix.shard == 1 && matrix.name == 'x86_64-linux'"
HOSTED_RUN = (
    "export AH_HOME=$(mktemp -d)\n"
    "trap 'rm -rf \"$AH_HOME\"' EXIT\n"
    "just test-ah-cli-integration-linux --locked --retries 0\n"
)
HOSTED_SUITES = (
    "session_report",
    "supervisor_notify_endpoint",
    "daemon_rest",
    "recorder_daemon_channel",
    "unsandboxed_stop_reaps_agent_tree",
    "sub_session_reporting",
)
SANDBOX_FILTER = "binary(sub_session_reporting) & test(/sandbox/)"
SANDBOXED_SUB_SESSION_TESTS = {
    "a_sandboxed_sub_session_can_send_its_blocker_command",
    "a_sandboxed_background_job_still_running_at_settle_is_annotated",
    "r6_sandbox_observation_survives_scrub_without_recorder",
}

PREREQ_RUN = "scripts/check-sandbox-isolation-prereqs.sh --provision"
ISOLATION_STEP = "Run Linux sandbox isolation suites"
SANDBOXED_STEP = "Run sandboxed session suites"
SANDBOXED_RUN = "just test-sandboxed-session-suites-linux --locked --retries 0"
ZFS_LIST_STEP = "List the ZFS-only tests this runner does not run"
ZFS_LIST_RUN = "just list-sandbox-repository-boundary-zfs-tests"
ZFS_VARIABLE = "SANDBOX_REPOSITORY_BOUNDARY_ZFS_TESTS"
# `ah branch create --fs-snapshots zfs` or AH_TEST_ZFS=1: a ZFS pool and the
# ah-fs-snapshots daemon, which no hosted or ephemeral runner has.
ZFS_TESTS = (
    "w6f_zfs_whole_workspace_is_writable",
    "w6f_inherited_branch_cli_preserves_launch_cwd",
    "w6g_member_created_branch_static_workspace_commits",
    "w6g_member_create_exec_static_workspace_commits",
    "w6h_saved_branch_survives_source_changes",
)

WRAPPERS = (
    '"{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- '
    '"{{root-dir}}/scripts/rust-test-binary-env.sh" '
)
NEXTEST = (
    "bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT=\"{{root-dir}}\" {{CARGO_DEBUG_ENV}} "
    "cargo nextest run -p ah-cli --profile single --no-tests=fail "
)
HOSTED_BODY = (
    WRAPPERS + NEXTEST
    + "".join(f"--test {suite} " for suite in HOSTED_SUITES)
    + f'-E "not ({SANDBOX_FILTER})" {{{{args}}}}\''
)
SANDBOXED_BODY = (
    WRAPPERS + '"{{root-dir}}/scripts/in-delegated-cgroup.sh" ' + NEXTEST
    + "--test sub_session_reporting --test sandbox_repository_boundary "
    + f'-E "({SANDBOX_FILTER}) | (binary(sandbox_repository_boundary) & not test(/^({{{{{ZFS_VARIABLE}}}}})$/))" {{{{args}}}}\''
)
ZFS_BODY = (
    WRAPPERS + NEXTEST
    + "--test sandbox_repository_boundary "
    + f'-E "test(/^({{{{{ZFS_VARIABLE}}}}})$/)" {{{{args}}}}\''
)
ZFS_LIST_BODY = f"@printf '%s\\n' \"{{{{{ZFS_VARIABLE}}}}}\" | tr '|' '\\n' | sed 's/^/zfs-only-test: /'"
ZFS_LIST_SED = "sed -n 's/^zfs-only-test: /::notice title=Not run here (needs ZFS and ah-fs-snapshots-daemon)::ah-cli sandbox_repository_boundary::/p'"


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def mandatory(node: dict, name: str) -> None:
    require("if" not in node, f"{name}: cannot conditionally skip coverage")
    require("continue-on-error" not in node, f"{name}: cannot mask failure")


def step(job: dict, name: str) -> dict:
    matches = [item for item in job["steps"] if item.get("name") == name]
    require(len(matches) == 1, f"expected exactly one {name!r} step")
    return matches[0]


def index(job: dict, name: str) -> int:
    return job["steps"].index(step(job, name))


def load(name: str) -> dict:
    # BaseLoader preserves GitHub's `on` key (YAML 1.1 otherwise coerces it).
    return yaml.load((WORKFLOWS / name).read_text(encoding="utf-8"), Loader=yaml.BaseLoader)


def check_triggers(name: str, push: list[str], pull_request: list[str]) -> dict:
    workflow = load(name)
    on = workflow["on"]
    require("merge_group" in on, f"{name}: merge_group trigger missing")
    require(on.get("push", {}).get("branches") == push, f"{name}: push must trigger on exactly {push}")
    require(
        on.get("pull_request", {}).get("branches") == pull_request,
        f"{name}: pull_request must trigger on exactly {pull_request}",
    )
    for event in ("push", "pull_request"):
        for key in ("paths", "paths-ignore"):
            require(key not in on[event], f"{name}: cannot path-filter the {event} trigger")
    return workflow


def recipe_body(recipe: dict) -> str:
    """Render a recipe from Just's AST, keeping its literal argv and substitutions."""
    lines = []
    for line in recipe["body"]:
        parts = []
        for item in line:
            if isinstance(item, str):
                parts.append(item)
            elif item == [["call", "just_executable"]]:
                parts.append("{{just_executable()}}")
            else:
                require(
                    len(item) == 1 and len(item[0]) == 2 and item[0][0] == "variable",
                    "recipe must retain literal argv and variable substitutions",
                )
                parts.append("{{" + item[0][1] + "}}")
        lines.append("".join(parts))
    return "\n".join(lines)


def recipe(recipes: dict, name: str, body: str | None = None) -> str:
    require(name in recipes, f"Just recipe {name!r} missing")
    entry = recipes[name]
    require(not entry["attributes"], f"{name}: recipe cannot be platform-conditional")
    rendered = recipe_body(entry)
    if body is not None:
        require(rendered == body, f"{name}: recipe body changed:\n{rendered}\nexpected:\n{body}")
    return rendered


def test_names(source: Path) -> set[str]:
    text = source.read_text(encoding="utf-8")
    return set(re.findall(r"#\[test\]\s*(?:#\[[^\]]*\]\s*)*fn\s+(\w+)\s*\(", text))


def main(just: str) -> None:
    ci = check_triggers("ci.yml", push=["agents"], pull_request=["dev", "agents"])
    check_triggers("nix-ci.yml", push=["dev", "agents"], pull_request=["dev", "agents"])
    check_triggers("durable-ha-ci.yml", push=["agents"], pull_request=["dev", "agents"])
    jobs = ci["jobs"]

    for name in ALWAYS_ON_JOBS:
        require("if" not in jobs[name], f"{name}: the always-on set cannot be conditioned on the event")
    for name in ("rust-tests", "typescript-tests"):
        require(jobs[name].get("if") == "always()", f"{name}: aggregate must inspect failed and skipped dependencies")
    for name in PUSH_GATED_JOBS:
        require(jobs[name].get("if") == PUSH_GATE, f"{name}: the expensive non-gate jobs stay off pushes to agents")

    lint = jobs["lint"]
    mandatory(lint, "lint")
    require(step(lint, CONTRACT_STEP) == {"name": CONTRACT_STEP, "run": CONTRACT_RUN}, "lint must execute the unmasked contract")
    require(index(lint, CONTRACT_STEP) < index(lint, "Run Lint"), "contract must precede broader lint")

    test = jobs["test"]
    hosted = step(test, HOSTED_STEP)
    require(
        hosted == {"name": HOSTED_STEP, "if": HOSTED_IF, "run": HOSTED_RUN},
        f"hosted integration step must be Linux-only, unmasked and exact:\n{hosted!r}",
    )
    unit = [i for i, item in enumerate(test["steps"]) if "test-rust-unit-shard" in item.get("run", "")]
    require(len(unit) == 1 and unit[0] < index(test, HOSTED_STEP), "the --lib shard runs before the hosted integration suites")
    plugin_host = step(test, "Run complete plugin-host package tests")
    require(plugin_host.get("run") == "just test-plugin-host --locked --retries 0", "plugin-host package step changed")
    mandatory(plugin_host, "plugin-host package step")

    isolation = jobs["sandbox-isolation"]
    mandatory(isolation, "sandbox-isolation")
    require(isolation["env"].get("AH_RUN_CI_SKIPPED_TESTS") == "1", "sandbox-isolation must fail, never skip")
    require(isolation["runs-on"] == ["self-hosted", "linux", "x64", "ephemeral"], "sandbox-isolation needs the ephemeral guest")
    prereq = [i for i, item in enumerate(isolation["steps"]) if item.get("run") == PREREQ_RUN]
    require(len(prereq) == 1, "exactly one prerequisite provisioning step required")
    mandatory(isolation["steps"][prereq[0]], "prerequisite step")
    require(step(isolation, ISOLATION_STEP) == {"name": ISOLATION_STEP, "run": "just test-sandbox-isolation"}, "isolation suites step changed")
    require(step(isolation, SANDBOXED_STEP) == {"name": SANDBOXED_STEP, "run": SANDBOXED_RUN}, "sandboxed session suites step must be unmasked and exact")
    require(prereq[0] < index(isolation, SANDBOXED_STEP), "capabilities are verified before the sandboxed suites run")
    zfs_list = step(isolation, ZFS_LIST_STEP)
    mandatory(zfs_list, "ZFS list step")
    require(
        zfs_list["run"] == f"{ZFS_LIST_RUN} | {ZFS_LIST_SED}\n",
        "the ZFS-only tests are listed through the shared recipe and surface as run annotations, "
        "selected by the recipe's prefix (the recipe shell prints the dev-shell banner on stdout)",
    )

    gate = jobs["rust-tests"]
    require(set(gate["needs"]) == {"test", "commercial-platform-pg", "sandbox-isolation"}, "both integration legs feed the Rust tests gate")

    parsed = subprocess.run(
        [just, "--justfile", str(ROOT / "Justfile"), "--dump", "--dump-format", "json"],
        check=True, text=True, encoding="utf-8", capture_output=True, timeout=30,
    )
    dump = json.loads(parsed.stdout)
    recipes = dump["recipes"]
    recipe(recipes, "test-ah-cli-integration-linux", HOSTED_BODY)
    recipe(recipes, "test-sandboxed-session-suites-linux", SANDBOXED_BODY)
    recipe(recipes, "test-sandbox-repository-boundary-zfs", ZFS_BODY)
    recipe(recipes, "list-sandbox-repository-boundary-zfs-tests", ZFS_LIST_BODY)
    recipe(
        recipes,
        "test-agents-branch-ci-contract",
        '@bash "{{root-dir}}/tests/agents-branch-ci-contract-test" "{{just_executable()}}"',
    )
    variable = dump["assignments"].get(ZFS_VARIABLE)
    require(variable is not None and variable["value"] == "|".join(ZFS_TESTS), f"{ZFS_VARIABLE} must name exactly the ZFS-only tests")

    # The suites this contract does not move stay where they already run.
    isolation_body = recipe(recipes, "test-sandbox-isolation")
    require("-p sandbox-core" in isolation_body, "fork_safety_e2e runs with the sandbox-core package in the isolation job")
    require("--test sandbox_isolation_linux" in isolation_body, "sandbox_isolation_linux runs in the isolation job")
    plugin_host_body = recipe(recipes, "test-plugin-host")
    require("-p ah-plugin-host" in plugin_host_body and "--lib" not in plugin_host_body, "command_supervisor runs with the complete plugin-host package")

    for suite in HOSTED_SUITES + ("sandbox_repository_boundary",):
        require((ROOT / "crates/ah-cli/tests" / f"{suite}.rs").is_file(), f"ah-cli integration suite {suite} missing")
    sub_session = test_names(ROOT / "crates/ah-cli/tests/sub_session_reporting.rs")
    require(
        {name for name in sub_session if "sandbox" in name} == SANDBOXED_SUB_SESSION_TESTS,
        "the sandbox filter must select exactly the sandboxed sub_session_reporting tests",
    )
    boundary = test_names(ROOT / "crates/ah-cli/tests/sandbox_repository_boundary.rs")
    require(set(ZFS_TESTS) <= boundary, f"ZFS-only test names drifted: {set(ZFS_TESTS) - boundary}")

    cgroup = ROOT / "scripts/in-delegated-cgroup.sh"
    require(cgroup.is_file() and os.access(cgroup, os.X_OK), "in-delegated-cgroup.sh must be an executable wrapper")
    require("Delegate=yes" in cgroup.read_text(encoding="utf-8"), "the wrapper must request a delegated scope")
    prereqs = (ROOT / "scripts/check-sandbox-isolation-prereqs.sh").read_text(encoding="utf-8")
    require("slirp4netns" in prereqs, "the egress uplink tool is a declared prerequisite")

    wrapper = (ROOT / "tests/agents-branch-ci-contract-test").read_text(encoding="utf-8")
    require(
        'if ! python3 "${root}/tests/agents_branch_ci_contract.py" "$1" >"$log_file" 2>&1; then' in wrapper
        and "  exit 1\nfi" in wrapper,
        "contract wrapper must execute the Python checker and propagate failure",
    )
    print("agents-branch triggers, push gating, integration steps and Just recipes verified")


if __name__ == "__main__":
    main(sys.argv[1])
