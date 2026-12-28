#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""No CI runs on `agents`, and the Linux integration suites run where their capabilities are.

Policy: metacraft-dev-guidelines policies/branching-policy.md, "`agents` Has
No CI: Local Gates Only" (operator decision 2026-09-29) and its branch table:
no workflow triggers on a push to `agents` and none runs on a pull request
whose base is `agents`; an `agents-to-dev-<date>` stabilisation branch has "No
CI on push; CI runs only on its pull request into `dev`". The gates on `agents`
are local (pre-commit checks, enforced at push by reprobuild's push gateway and
test certificates). The CI that was briefly re-added on `agents` queued 27
push runs on the org's Linux pool on 2026-10-21
(issues/2026-10-21-agents-branch-ci-removed-per-policy.org). Changing this is
an operator decision, not a contract edit.

This contract pins:

* the policy, over every workflow in .github/workflows: no `push` trigger
  matches `agents` or an `agents-to-dev-*` branch, and no `pull_request` /
  `pull_request_target` trigger matches base `agents`, evaluated with GitHub's
  branch-filter semantics (globs, `!` negation, `branches-ignore`, a missing
  filter matching every branch, a tags-only push matching none);
* ci.yml, nix-ci.yml and durable-ha-ci.yml run on the promotion PR into `dev`
  and in the merge queue, unfiltered by path, and ci.yml stays dispatchable
  by hand so anyone can still run CI on `agents` deliberately;
* the integration suites run in the job whose runner provides what they need
  -- the generic Linux shard for the suites that need only the `ah` binary,
  the sandbox-isolation guest (user namespaces, cgroup delegation, user bus)
  for the sandboxed ones, failing rather than skipping -- and the ZFS-only
  tests are listed by name instead of failing or vanishing;
* a hand-dispatched CI run on `agents` starts no site deploy;
* the jobs that carry coverage run unconditionally, except for one
  condition: lint, test-matrix and sandbox-isolation carry exactly the
  same-repository condition (they run for a pull request only when its branch
  is in this repository), and the `Rust tests` gate exactly that condition
  joined to `always()`. A missing or any other condition is refused.

The checks bind semantics, not text: the `Rust tests` gate script, the
test-matrix generator, scripts/in-delegated-cgroup.sh and
scripts/check-sandbox-isolation-prereqs.sh are RUN here with stubbed inputs.
Parse Actions YAML and Just's recipe AST otherwise; no Cargo build, network
service or mutable baseline is needed. tests/agents_branch_ci_contract_mutations.py
proves each check by applying the mutation it exists to reject.
"""

from __future__ import annotations

import argparse
import fnmatch
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile

import yaml


DEFAULT_ROOT = Path(__file__).resolve().parents[1]

# Branches no workflow may run on (policy: see the module docstring). The
# `agents-to-dev-*` name is a sample of the dated stabilisation branch; the
# filters are evaluated against it, so `agents-to-dev-*`, `agents*` and `**`
# all match it.
NO_PUSH_CI_BRANCHES = ("agents", "agents-to-dev-2026-10-21")
NO_PULL_REQUEST_CI_BASES = ("agents",)
PULL_REQUEST_EVENTS = ("pull_request", "pull_request_target")

# The condition lint, test-matrix and sandbox-isolation carry: each runs for a pull request only
# when the pull request's branch is in this repository. Compared character for
# character with the job's `if:` as BaseLoader reads it.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
)
# The `Rust tests` gate inspects failed legs, so `always()` stays in its
# condition, joined to the same-repository condition in this exact form.
GATE_IF = f"({SAME_REPOSITORY}) && (always())"

CONTRACT_STEP = "Verify agents-branch CI policy"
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
# The suites the sandboxed recipe runs: the sandboxed sub_session_reporting
# tests, every connector_broker_launch test (each launches `ah claude` in the
# real sandbox; Department SaaS Connectors M7d), every connector_approved_call
# test (each runs an approved call's connector in a fresh sandbox; M7e) and the
# boundary suite.
SANDBOXED_SUITES = (
    "sub_session_reporting",
    "connector_broker_launch",
    "connector_approved_call",
    "sandbox_repository_boundary",
)
SANDBOXED_SUB_SESSION_TESTS = {
    "a_sandboxed_sub_session_can_send_its_blocker_command",
    "a_sandboxed_background_job_still_running_at_settle_is_annotated",
    "r6_sandbox_observation_survives_scrub_without_recorder",
}

PREREQ_RUN = "scripts/check-sandbox-isolation-prereqs.sh --provision"
ISOLATION_STEP = "Run Linux sandbox isolation suites"
SANDBOXED_STEP = "Run sandboxed session suites"
SANDBOXED_RUN = "just test-sandboxed-session-suites-linux --locked --retries 0"
CAPTURE_STEP = "Run sandboxed request capture test"
CAPTURE_RUN = "just test-sandboxed-capture-linux --locked --retries 0"
CAPTURE_TEST = "sandboxed_capture_reaches_the_recorder_through_the_notification_sink"
CAPTURE_SUITE = "crates/ah-command-trace-e2e-tests/tests/transparent_capture_ahr.rs"
# The suite writes its logs below its own crate, not below the workspace's target.
CAPTURE_LOGS = "crates/ah-command-trace-e2e-tests/target/test-logs/"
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
ZFS_DOC = "docs/Sandbox-Isolation-Testing.md"
ZFS_DOC_LEAD = "**Not run in CI, listed by name.**"

ISOLATION_UPLOAD_STEP = "Upload isolation test logs"
# The nextest profiles whose junit the isolation job's recipes write:
# `test-sandbox-isolation` uses the default profile, the sandboxed session
# suites `--profile single`.
ISOLATION_JUNIT = ("target/nextest/default/junit.xml", "target/nextest/single/junit.xml")
SKIPPED_UPLOAD_STEP = "Upload skipped tests report"
SKIPPED_ARTIFACT_PATTERN = "skipped-tests-*"
ISOLATION_SKIPPED_ARTIFACT = "skipped-tests-sandbox-isolation"

WRAPPERS = (
    '"{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/with-ephemeral-postgres.sh" -- '
    '"{{root-dir}}/scripts/rust-test-binary-env.sh" '
)
CGROUP_WRAPPER = '"{{root-dir}}/scripts/in-delegated-cgroup.sh" '
NEXTEST = (
    "bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT=\"{{root-dir}}\" {{CARGO_DEBUG_ENV}} "
    "cargo nextest run -p ah-cli --profile single --no-tests=fail "
)
# The caller's arguments, re-quoted onto the `bash -c` string (see `quote-args`
# in the Justfile): splicing `{{args}}` there let the shell re-parse a filter
# such as `-E 'test(a) | test(b)'` into a pipe.
ARGS = "'\"$({{quote-args}})\""
HOSTED_BODY = (
    WRAPPERS + NEXTEST
    + "".join(f"--test {suite} " for suite in HOSTED_SUITES)
    + f'-E "not ({SANDBOX_FILTER})"' + ARGS
)
SANDBOXED_BODY = (
    WRAPPERS + CGROUP_WRAPPER + NEXTEST
    + "".join(f"--test {suite} " for suite in SANDBOXED_SUITES)
    + f'-E "({SANDBOX_FILTER}) | binary(connector_broker_launch) | binary(connector_approved_call) | (binary(sandbox_repository_boundary) & not test(/^({{{{{ZFS_VARIABLE}}}}})$/))"' + ARGS
)
# No Postgres, and no delegated cgroup: the launch asks systemd for its own scope.
CAPTURE_BODY = (
    '"{{root-dir}}/scripts/run-test-suite.sh" "{{root-dir}}/scripts/rust-test-binary-env.sh" '
    "bash -c 'CI_SKIP_TRACKER_WORKSPACE_ROOT=\"{{root-dir}}\" {{CARGO_DEBUG_ENV}} "
    "cargo nextest run -p ah-command-trace-e2e-tests --profile single --no-tests=fail "
    f'--test transparent_capture_ahr -E "test(={CAPTURE_TEST})"' + ARGS
)
# The ZFS-host recipe runs the same suite, so it needs the same delegated cgroup.
ZFS_BODY = (
    WRAPPERS + CGROUP_WRAPPER + NEXTEST
    + "--test sandbox_repository_boundary "
    + f'-E "test(/^({{{{{ZFS_VARIABLE}}}}})$/)"' + ARGS
)
ZFS_LIST_BODY = f"@printf '%s\\n' \"{{{{{ZFS_VARIABLE}}}}}\" | tr '|' '\\n' | sed 's/^/zfs-only-test: /'"
ZFS_LIST_SED = "sed -n 's/^zfs-only-test: /::notice title=Not run here (needs ZFS and ah-fs-snapshots-daemon)::ah-cli sandbox_repository_boundary::/p'"
# GitHub's default `run` shell is `bash -e {0}` without pipefail: a failing
# recipe before the `sed` would otherwise print nothing and pass.
ZFS_LIST_SCRIPT = f"set -o pipefail\n{ZFS_LIST_RUN} | {ZFS_LIST_SED}\n"

GATE_JOBS = ("test", "commercial-platform-pg", "sandbox-isolation")
RESULTS = ("success", "failure", "cancelled", "skipped")

# The seam scripts/in-delegated-cgroup.sh exposes for this contract: where the
# cgroup2 hierarchy is mounted (default /sys/fs/cgroup).
CGROUP_FS_ENV = "AH_CGROUP_FS"
PREREQ_TOOLS = ("python3", "setsid", "unshare", "sleep", "sh", "slirp4netns")
# What check-sandbox-isolation-prereqs.sh itself needs on PATH to reach its
# tool loop; everything else it probes may be missing without hiding the
# result this contract reads (the per-tool lines and the exit status).
PREREQ_SCRIPT_NEEDS = ("uname", "stat", "unshare", "mktemp", "mkdir", "rm", "id", "seq", "true", "mount")


class ContractError(AssertionError):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def mandatory(node: dict, name: str, condition: str | None = None) -> None:
    """No `if:` on `node`; with `condition`, an `if:` equal to it, character for character, is required."""
    if condition is None:
        require("if" not in node, f"{name}: cannot conditionally skip coverage")
    else:
        require(
            node.get("if") == condition,
            f"{name}: cannot conditionally skip coverage; the only condition allowed is exactly {condition!r}",
        )
    require("continue-on-error" not in node, f"{name}: cannot mask failure")


def step(job: dict, name: str) -> dict:
    matches = [item for item in job["steps"] if item.get("name") == name]
    require(len(matches) == 1, f"expected exactly one {name!r} step")
    return matches[0]


def index(job: dict, name: str) -> int:
    return job["steps"].index(step(job, name))


def as_list(value) -> list:
    return value if isinstance(value, list) else [value]


class Contract:
    def __init__(self, root: Path, just: str) -> None:
        self.root = root
        self.just = just
        self.workflows = root / ".github" / "workflows"
        self.scratch = Path(tempfile.mkdtemp(prefix="agents-branch-ci-contract.", dir=scratch_parent(root)))

    def close(self) -> None:
        shutil.rmtree(self.scratch, ignore_errors=True)

    def load(self, name: str) -> dict:
        # BaseLoader preserves GitHub's `on` key (YAML 1.1 otherwise coerces it)
        # and keeps every scalar a string, as the Actions runtime sees it.
        return yaml.load((self.workflows / name).read_text(encoding="utf-8"), Loader=yaml.BaseLoader)

    # -- the policy: nothing runs on `agents` -----------------------------

    def workflow_files(self) -> list[Path]:
        files = sorted([*self.workflows.glob("*.yml"), *self.workflows.glob("*.yaml")])
        require(files, f"no workflows found under {self.workflows}")
        return files

    def check_policy(self) -> None:
        for path in self.workflow_files():
            on = self.load(path.name).get("on")
            require(on is not None, f"{path.name}: no `on` key")
            for branch in NO_PUSH_CI_BRANCHES:
                require(
                    not triggers_on_branch(on, "push", branch),
                    f"{path.name}: runs on pushes to {branch!r}; no CI runs on `agents` or `agents-to-dev-*` "
                    "(branching-policy.md, \"`agents` Has No CI: Local Gates Only\")",
                )
            for event in PULL_REQUEST_EVENTS:
                for base in NO_PULL_REQUEST_CI_BASES:
                    require(
                        not triggers_on_branch(on, event, base),
                        f"{path.name}: runs on {event} into {base!r}; no CI runs on `agents` "
                        "(branching-policy.md, \"`agents` Has No CI: Local Gates Only\")",
                    )

    def check_triggers(self, name: str, push: list[str] | None, pull_request: list[str]) -> dict:
        """The promotion PR into `dev` and the merge queue run the workflow, unfiltered by path."""
        workflow = self.load(name)
        on = workflow["on"]
        require("merge_group" in on, f"{name}: merge_group trigger missing")
        require("workflow_dispatch" in on, f"{name}: workflow_dispatch missing (the way to run CI on `agents` by hand)")
        if push is None:
            require("push" not in on, f"{name}: must not run on pushes")
        else:
            require(on.get("push", {}).get("branches") == push, f"{name}: push must trigger on exactly {push}")
        require(
            on.get("pull_request", {}).get("branches") == pull_request,
            f"{name}: pull_request must trigger on exactly {pull_request} (the promotion PR)",
        )
        for event in ("push", "pull_request"):
            if event in on:
                for key in ("paths", "paths-ignore"):
                    require(key not in on[event], f"{name}: cannot path-filter the {event} trigger")
        return workflow

    # -- the Rust tests gate script, executed ------------------------------

    def gate_exit(self, script: str, results: dict[str, str], event: str) -> int:
        rendered = script
        for job, result in results.items():
            rendered = rendered.replace("${{ needs.%s.result }}" % job, result)
        rendered = rendered.replace("${{ github.event_name }}", event)
        require("${{" not in rendered, f"rust-tests: the gate script uses an expression this contract does not stub:\n{rendered}")
        return subprocess.run(["bash", "-e", "-c", rendered], capture_output=True, text=True, timeout=30).returncode

    def check_gate(self, jobs: dict) -> None:
        gate = jobs["rust-tests"]
        require(set(as_list(gate["needs"])) == set(GATE_JOBS), "the integration legs and the platform leg feed the Rust tests gate")
        scripts = [item["run"] for item in gate["steps"] if "run" in item]
        require(len(scripts) == 1 and len(gate["steps"]) == 1, "rust-tests: one run step inspects the results")
        require(
            gate.get("if") == GATE_IF,
            f"rust-tests: the gate inspects failed legs, so its condition is exactly {GATE_IF!r}",
        )
        script = scripts[0]
        green = {job: "success" for job in GATE_JOBS}
        for event in ("pull_request", "merge_group", "workflow_dispatch"):
            require(self.gate_exit(script, green, event) == 0, f"rust-tests: all legs green must pass on {event}")
            for job in GATE_JOBS:
                for result in RESULTS:
                    if result == "success":
                        continue
                    outcome = dict(green, **{job: result})
                    require(
                        self.gate_exit(script, outcome, event) == 1,
                        f"rust-tests: on {event} with {job}={result} the gate must fail",
                    )

    # -- the shard matrix, generated ---------------------------------------

    def generate_matrix(self, jobs: dict) -> list[dict]:
        job = jobs["test-matrix"]
        mandatory(job, "test-matrix", SAME_REPOSITORY)
        generators = [item for item in job["steps"] if item.get("id") == "generate"]
        require(len(generators) == 1 and "run" in generators[0], "test-matrix: one `generate` run step emits the matrix")
        output = self.scratch / "github-output"
        output.write_text("", encoding="utf-8")
        run = subprocess.run(
            ["bash", "-e", "-c", generators[0]["run"]],
            env={**os.environ, "GITHUB_OUTPUT": str(output)},
            capture_output=True, text=True, timeout=30,
        )
        require(run.returncode == 0, f"test-matrix: generator failed:\n{run.stderr}")
        lines = [line for line in output.read_text(encoding="utf-8").splitlines() if line.startswith("matrix=")]
        require(len(lines) == 1, "test-matrix: generator must write exactly one `matrix=` output")
        return json.loads(lines[0][len("matrix="):])["include"]

    @staticmethod
    def matches(condition: str, entry: dict) -> bool:
        """Evaluate a step `if` of the form `matrix.k == v && ...` against a matrix entry."""
        for clause in condition.split(" && "):
            match = re.fullmatch(r"matrix\.(\w+) == (?:'([^']*)'|(\d+))", clause.strip())
            require(match is not None, f"unsupported matrix condition {clause!r}")
            key, text, number = match.groups()
            expected = text if text is not None else int(number)
            if entry.get(key) != expected:
                return False
        return True

    def check_shards(self, jobs: dict) -> None:
        entries = self.generate_matrix(jobs)
        test = jobs["test"]
        require(as_list(test.get("needs")) == ["test-matrix"], "test: consumes the generated matrix")
        require(
            test["strategy"].get("matrix") == "${{ fromJson(needs.test-matrix.outputs.matrix) }}",
            "test: the matrix is the generator's output",
        )
        require(
            test.get("continue-on-error") == "${{ matrix.allowedToFail }}",
            "test: a shard's failure is masked only through the matrix's allowedToFail",
        )
        linux = [entry for entry in entries if entry.get("name") == "x86_64-linux"]
        require(linux, "test-matrix: no x86_64-linux shard is generated, so the Rust gate and the integration step run on no Linux runner")
        for entry in linux:
            require(entry.get("allowedToFail") is False, f"test-matrix: a Linux shard may not be allowed to fail: {entry}")
            require("linux" in entry.get("runner", []), f"test-matrix: Linux shard must run on a linux runner: {entry}")
            require(entry.get("total") == len(linux), f"test-matrix: shard total must equal the shard count: {entry}")
        hosted = step(test, HOSTED_STEP)
        require(
            hosted == {"name": HOSTED_STEP, "if": HOSTED_IF, "run": HOSTED_RUN},
            f"hosted integration step must be Linux-only, unmasked and exact:\n{hosted!r}",
        )
        hosts = [entry for entry in entries if self.matches(HOSTED_IF, entry)]
        require(len(hosts) == 1 and hosts[0] in linux, f"the hosted integration step must run on exactly one generated Linux shard, matched {hosts}")
        unit = [i for i, item in enumerate(test["steps"]) if "test-rust-unit-shard" in item.get("run", "")]
        require(len(unit) == 1 and unit[0] < index(test, HOSTED_STEP), "the --lib shard runs before the hosted integration suites")
        plugin_host = step(test, "Run complete plugin-host package tests")
        require(plugin_host.get("run") == "just test-plugin-host --locked --retries 0", "plugin-host package step changed")
        mandatory(plugin_host, "plugin-host package step")

    # -- the isolation job -------------------------------------------------

    def check_isolation(self, jobs: dict) -> None:
        isolation = jobs["sandbox-isolation"]
        mandatory(isolation, "sandbox-isolation", SAME_REPOSITORY)
        require(isolation["env"].get("AH_RUN_CI_SKIPPED_TESTS") == "1", "sandbox-isolation must fail, never skip")
        require(isolation["runs-on"] == ["self-hosted", "linux", "x64", "ephemeral"], "sandbox-isolation needs the ephemeral guest")
        prereq = [i for i, item in enumerate(isolation["steps"]) if item.get("run") == PREREQ_RUN]
        require(len(prereq) == 1, "exactly one prerequisite provisioning step required")
        mandatory(isolation["steps"][prereq[0]], "prerequisite step")
        require(step(isolation, ISOLATION_STEP) == {"name": ISOLATION_STEP, "run": "just test-sandbox-isolation"}, "isolation suites step changed")
        require(step(isolation, SANDBOXED_STEP) == {"name": SANDBOXED_STEP, "run": SANDBOXED_RUN}, "sandboxed session suites step must be unmasked and exact")
        require(prereq[0] < index(isolation, SANDBOXED_STEP), "capabilities are verified before the sandboxed suites run")
        require(step(isolation, CAPTURE_STEP) == {"name": CAPTURE_STEP, "run": CAPTURE_RUN}, "sandboxed request capture step must be unmasked and exact")
        require(prereq[0] < index(isolation, CAPTURE_STEP), "capabilities are verified before the sandboxed request capture runs")
        zfs_list = step(isolation, ZFS_LIST_STEP)
        mandatory(zfs_list, "ZFS list step")
        require(
            zfs_list["run"] == ZFS_LIST_SCRIPT,
            "the ZFS-only tests are listed through the shared recipe under pipefail and surface as run "
            "annotations, selected by the recipe's prefix (the recipe shell prints the dev-shell banner on stdout)",
        )
        upload = step(isolation, ISOLATION_UPLOAD_STEP)
        require(upload.get("if") == "failure()", "isolation logs upload on failure")
        paths = upload["with"]["path"].split()
        for junit in ISOLATION_JUNIT:
            require(junit in paths, f"isolation logs upload must collect {junit} (the sandboxed session suites write the `single` profile)")
        require("target/test-logs/" in paths, "isolation logs upload must collect the per-test logs")
        require(CAPTURE_LOGS in paths, f"isolation logs upload must collect {CAPTURE_LOGS} (the sandboxed request capture test logs there)")
        skipped = step(isolation, SKIPPED_UPLOAD_STEP)
        require(skipped.get("if") == "always()", "the isolation job's skip records upload on every outcome")
        require(skipped["with"].get("name") == ISOLATION_SKIPPED_ARTIFACT, "isolation skip records artifact name")
        require(skipped["with"].get("path") == ".ci-skipped-tests/", "isolation skip records path")
        require(skipped["with"].get("include-hidden-files") == "true", "the skip records live in a dot-directory")

        report = jobs["report-skipped-tests"]
        require(
            {"test", "sandbox-isolation"} <= set(as_list(report["needs"])),
            "report-skipped-tests must wait for the isolation job, or its skips go unreported",
        )
        downloads = [item for item in report["steps"] if item.get("uses", "").startswith("actions/download-artifact@")]
        require(len(downloads) == 1, "report-skipped-tests downloads the skip records once")
        pattern = downloads[0]["with"].get("pattern")
        require(pattern == SKIPPED_ARTIFACT_PATTERN and fnmatch.fnmatchcase(ISOLATION_SKIPPED_ARTIFACT, pattern), "the isolation skip records match the report's artifact pattern")

    # -- Just recipes ------------------------------------------------------

    @staticmethod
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

    def recipe(self, recipes: dict, name: str, body: str | None = None) -> str:
        require(name in recipes, f"Just recipe {name!r} missing")
        entry = recipes[name]
        # `[positional-arguments]` is how a recipe forwards its `*args` intact;
        # any other attribute (`[linux]`, `[unix]`, ...) could drop the recipe
        # on some platform.
        require(
            all(attribute == "positional-arguments" for attribute in entry["attributes"]),
            f"{name}: recipe cannot be platform-conditional",
        )
        rendered = self.recipe_body(entry)
        if body is not None:
            require(rendered == body, f"{name}: recipe body changed:\n{rendered}\nexpected:\n{body}")
        return rendered

    def check_recipes(self) -> None:
        parsed = subprocess.run(
            [self.just, "--justfile", str(self.root / "Justfile"), "--dump", "--dump-format", "json"],
            check=True, text=True, encoding="utf-8", capture_output=True, timeout=30,
        )
        dump = json.loads(parsed.stdout)
        recipes = dump["recipes"]
        self.recipe(recipes, "test-ah-cli-integration-linux", HOSTED_BODY)
        self.recipe(recipes, "test-sandboxed-session-suites-linux", SANDBOXED_BODY)
        self.recipe(recipes, "test-sandboxed-capture-linux", CAPTURE_BODY)
        self.recipe(recipes, "test-sandbox-repository-boundary-zfs", ZFS_BODY)
        self.recipe(recipes, "list-sandbox-repository-boundary-zfs-tests", ZFS_LIST_BODY)
        self.recipe(
            recipes,
            "test-agents-branch-ci-contract",
            '@bash "{{root-dir}}/tests/agents-branch-ci-contract-test" "{{just_executable()}}"',
        )
        variable = dump["assignments"].get(ZFS_VARIABLE)
        require(variable is not None and variable["value"] == "|".join(ZFS_TESTS), f"{ZFS_VARIABLE} must name exactly the ZFS-only tests")

        # The suites this contract does not move stay where they already run.
        isolation_body = self.recipe(recipes, "test-sandbox-isolation")
        require("-p sandbox-core" in isolation_body, "fork_safety_e2e runs with the sandbox-core package in the isolation job")
        require("--test sandbox_isolation_linux" in isolation_body, "sandbox_isolation_linux runs in the isolation job")
        plugin_host_body = self.recipe(recipes, "test-plugin-host")
        require("-p ah-plugin-host" in plugin_host_body and "--lib" not in plugin_host_body, "command_supervisor runs with the complete plugin-host package")

    # -- the suites and the documentation ----------------------------------

    @staticmethod
    def test_names(source: Path) -> set[str]:
        text = source.read_text(encoding="utf-8")
        return set(re.findall(r"#\[test\]\s*(?:#\[[^\]]*\]\s*)*fn\s+(\w+)\s*\(", text))

    def check_suites(self) -> None:
        for suite in HOSTED_SUITES + SANDBOXED_SUITES:
            require((self.root / "crates/ah-cli/tests" / f"{suite}.rs").is_file(), f"ah-cli integration suite {suite} missing")
        sub_session = self.test_names(self.root / "crates/ah-cli/tests/sub_session_reporting.rs")
        require(
            {name for name in sub_session if "sandbox" in name} == SANDBOXED_SUB_SESSION_TESTS,
            "the sandbox filter must select exactly the sandboxed sub_session_reporting tests",
        )
        boundary = self.test_names(self.root / "crates/ah-cli/tests/sandbox_repository_boundary.rs")
        require(set(ZFS_TESTS) <= boundary, f"ZFS-only test names drifted: {set(ZFS_TESTS) - boundary}")
        capture = (self.root / CAPTURE_SUITE).read_text(encoding="utf-8")
        require(f"async fn {CAPTURE_TEST}()" in capture, f"{CAPTURE_SUITE}: the sandboxed request capture test is gone or renamed")

    def check_docs(self) -> None:
        text = (self.root / ZFS_DOC).read_text(encoding="utf-8")
        require(text.count(ZFS_DOC_LEAD) == 1, f"{ZFS_DOC}: the not-run list is introduced once by {ZFS_DOC_LEAD!r}")
        listed: list[str] = []
        in_list = False
        for line in text[text.index(ZFS_DOC_LEAD):].splitlines():
            match = re.fullmatch(r"- `(\w+)`", line)
            if match:
                in_list = True
                listed.append(match.group(1))
            elif in_list:
                break
        require(
            listed == list(ZFS_TESTS),
            f"{ZFS_DOC}: the documented not-run list must equal {ZFS_VARIABLE} ({listed} != {list(ZFS_TESTS)})",
        )

    # -- scripts/in-delegated-cgroup.sh, executed --------------------------

    def run_wrapper(self, name: str, cgroup_fs: Path, probe_fails: bool) -> tuple[subprocess.CompletedProcess, list[list[str]], Path]:
        case = self.scratch / f"wrapper-{name}"
        bindir = case / "bin"
        bindir.mkdir(parents=True)
        log = case / "systemd-run.argv"
        marker = case / "ran.argv"
        stub = bindir / "systemd-run"
        stub.write_text(
            "#!/usr/bin/env bash\n"
            "set -eu\n"
            # One `<call>` marker per invocation, then its argv one per line.
            f"{{ printf '<call>\\n'; printf '%s\\n' \"$@\"; }} >>{json.dumps(str(log))}\n"
            "[ \"${STUB_PROBE_FAILS:-0}\" = 1 ] && exit 1\n"
            # A real call ends with `-- <command>`; the probe has no `--`.
            "while [ $# -gt 0 ]; do [ \"$1\" = -- ] && { shift; exec \"$@\"; }; shift; done\n"
            "exit 0\n",
            encoding="utf-8",
        )
        stub.chmod(stub.stat().st_mode | stat.S_IXUSR)
        env = {
            **os.environ,
            "PATH": f"{bindir}:{os.environ['PATH']}",
            CGROUP_FS_ENV: str(cgroup_fs),
            "STUB_PROBE_FAILS": "1" if probe_fails else "0",
        }
        bash = shutil.which("bash") or "bash"
        command = [bash, "-c", 'printf "%s\\n" "$@" >"$1"', "_", str(marker), "arg with space", "$literal"]
        run = subprocess.run(
            [str(self.root / "scripts/in-delegated-cgroup.sh"), *command],
            env=env, capture_output=True, text=True, timeout=30,
        )
        calls: list[list[str]] = []
        for line in log.read_text(encoding="utf-8").splitlines() if log.exists() else []:
            if line == "<call>":
                calls.append([])
            else:
                calls[-1].append(line)
        return run, calls, marker

    def check_cgroup_wrapper(self) -> None:
        wrapper = self.root / "scripts/in-delegated-cgroup.sh"
        require(wrapper.is_file() and os.access(wrapper, os.X_OK), "in-delegated-cgroup.sh must be an executable wrapper")
        own = ""
        for line in Path("/proc/self/cgroup").read_text(encoding="utf-8").splitlines():
            if line.startswith("0::"):
                own = line[len("0::"):]
        require(own.startswith("/"), "this contract needs a cgroup v2 hierarchy (/proc/self/cgroup `0::` entry) to exercise the wrapper")
        expected_marker = ["arg with space", "$literal"]

        # Not writable: enter a delegated scope, and run the command unchanged.
        fs = self.scratch / "cgroupfs-unwritable"
        fs.mkdir()
        run, calls, marker = self.run_wrapper("delegate", fs, probe_fails=False)
        require(run.returncode == 0, f"wrapper must succeed through a delegated scope:\n{run.stderr}")
        # The probe (`... true`, no `--`) may precede the real call; judge the
        # real call's flags on their own.
        real = [call for call in calls if "--" in call]
        require(len(real) == 1, f"wrapper must enter exactly one scope through systemd-run: {calls}")
        scope = real[0][: real[0].index("--")]
        for flag in ("--user", "--scope"):
            require(flag in scope, f"the scope must be a transient user scope ({flag}): {scope}")
        require(
            any(scope[i] == "-p" and scope[i + 1] == "Delegate=yes" for i in range(len(scope) - 1)),
            f"the scope must request cgroup delegation (-p Delegate=yes): {scope}",
        )
        require(marker.is_file(), "the command must run inside the scope")
        require(marker.read_text(encoding="utf-8").splitlines()[1:] == expected_marker, "the wrapper must pass the command's argv through unchanged")

        # Already writable (an AH sandbox, a delegated scope): run directly.
        fs = self.scratch / "cgroupfs-writable"
        (fs / own.lstrip("/")).mkdir(parents=True)
        run, calls, marker = self.run_wrapper("direct", fs, probe_fails=False)
        require(run.returncode == 0 and marker.is_file(), f"wrapper must run the command directly in a writable cgroup:\n{run.stderr}")
        require(calls == [], f"a writable cgroup needs no scope, but systemd-run was called: {calls}")
        require(marker.read_text(encoding="utf-8").splitlines()[1:] == expected_marker, "the direct path must pass argv through unchanged")

        # Not writable and no delegation available: fail, do not degrade.
        fs = self.scratch / "cgroupfs-undelegatable"
        fs.mkdir()
        run, calls, marker = self.run_wrapper("refuse", fs, probe_fails=True)
        require(run.returncode != 0, "without a delegatable scope the wrapper must fail rather than run the suite where every test fails on `create child cgroup`")
        require(not marker.exists(), "without a delegated cgroup the command must not run")
        require("delegated cgroup" in run.stderr and "check-sandbox-isolation-prereqs.sh" in run.stderr, f"the refusal must say what is missing and where to look:\n{run.stderr}")

        run = subprocess.run([str(wrapper)], capture_output=True, text=True, timeout=30)
        require(run.returncode == 2 and "usage" in run.stderr, "the wrapper refuses an empty command")

    # -- scripts/check-sandbox-isolation-prereqs.sh, executed --------------

    def run_prereqs(self, name: str, tools: tuple[str, ...]) -> subprocess.CompletedProcess:
        bindir = self.scratch / f"prereqs-{name}"
        bindir.mkdir()
        for tool in set(tools) | set(PREREQ_SCRIPT_NEEDS):
            found = shutil.which(tool)
            if found is not None:
                (bindir / tool).symlink_to(found)
        bash = shutil.which("bash") or "bash"
        return subprocess.run(
            [bash, str(self.root / "scripts/check-sandbox-isolation-prereqs.sh")],
            env={**os.environ, "PATH": str(bindir)},
            capture_output=True, text=True, timeout=120,
        )

    def check_prereqs(self) -> None:
        for tool in ("python3", "setsid", "unshare", "sleep", "sh"):
            require(shutil.which(tool) is not None, f"this contract needs {tool} on PATH to exercise the prerequisite script")
        without = self.run_prereqs("without-slirp4netns", tuple(t for t in PREREQ_TOOLS if t != "slirp4netns"))
        lines = without.stdout.splitlines()
        require(
            any(re.fullmatch(r"ok\s+tool: python3\s+\S+", line) for line in lines),
            f"the prerequisite script must reach its tool loop (no `ok tool: python3` line):\n{without.stdout}\n{without.stderr}",
        )
        require(
            any(re.fullmatch(r"MISSING\s+tool: slirp4netns\s+.*", line) for line in lines),
            f"the egress uplink (slirp4netns) must be a declared prerequisite, reported MISSING when absent:\n{without.stdout}",
        )
        require(without.returncode != 0, "the prerequisite script must exit non-zero when a declared tool is missing")
        if shutil.which("slirp4netns") is not None:
            with_all = self.run_prereqs("with-slirp4netns", PREREQ_TOOLS)
            require(
                any(re.fullmatch(r"ok\s+tool: slirp4netns\s+\S+", line) for line in with_all.stdout.splitlines()),
                f"slirp4netns on PATH must be reported ok:\n{with_all.stdout}",
            )

    # -- the lint job runs this contract -----------------------------------

    def check_lint(self, jobs: dict) -> None:
        lint = jobs["lint"]
        mandatory(lint, "lint", SAME_REPOSITORY)
        require(step(lint, CONTRACT_STEP) == {"name": CONTRACT_STEP, "run": CONTRACT_RUN}, "lint must execute the unmasked contract")
        require(index(lint, CONTRACT_STEP) < index(lint, "Run Lint"), "contract must precede broader lint")
        wrapper = (self.root / "tests/agents-branch-ci-contract-test").read_text(encoding="utf-8")
        for checker in ("agents_branch_ci_contract.py", "agents_branch_ci_contract_mutations.py"):
            require(
                f'if ! python3 "${{root}}/tests/{checker}" "$1"' in wrapper and "  exit 1\nfi" in wrapper,
                f"contract wrapper must execute {checker} and propagate failure",
            )

    def check_deploys_and_skip_records(self) -> None:
        """A hand-dispatched CI run on `agents` must not start a site deploy, and
        the isolation job's skip records must reach the artifact it uploads."""
        deploy = self.load("deploy-sites.yml")
        run = deploy["on"].get("workflow_run")
        require(isinstance(run, dict), "deploy-sites.yml: workflow_run trigger missing")
        require("branches" not in run, "deploy-sites.yml: workflow_run must not use a branches allow-list (`**` lets every agents CI run deploy)")
        require(run.get("branches-ignore") == ["agents"], "deploy-sites.yml: workflow_run must ignore exactly the agents branch")
        parsed = subprocess.run(
            [self.just, "--justfile", str(self.root / "Justfile"), "--dump", "--dump-format", "json"],
            check=True, text=True, encoding="utf-8", capture_output=True, timeout=30,
        )
        recipes = json.loads(parsed.stdout)["recipes"]
        isolation = self.recipe(recipes, "test-sandbox-isolation").splitlines()
        require(isolation and all(line.startswith('CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" ') for line in isolation),
                "test-sandbox-isolation: every run must set CI_SKIP_TRACKER_WORKSPACE_ROOT, or its skip records land in the crate directory the upload never reads")
        for name in ("test-sandboxed-session-suites-linux", "test-sandboxed-capture-linux"):
            deps = [d["recipe"] for d in recipes[name].get("dependencies", [])]
            require("clean-ci-skipped-tests" not in deps,
                    f"{name}: must not clean skip records — it runs after test-sandbox-isolation in the same job")

    def run(self) -> None:
        self.check_policy()
        ci = self.check_triggers("ci.yml", push=None, pull_request=["dev"])
        self.check_triggers("nix-ci.yml", push=["dev"], pull_request=["dev"])
        self.check_triggers("durable-ha-ci.yml", push=None, pull_request=["dev"])
        jobs = ci["jobs"]
        self.check_lint(jobs)
        self.check_shards(jobs)
        self.check_isolation(jobs)
        self.check_gate(jobs)
        self.check_recipes()
        self.check_suites()
        self.check_docs()
        self.check_cgroup_wrapper()
        self.check_prereqs()
        self.check_deploys_and_skip_records()


def branch_glob(pattern: str) -> re.Pattern[str]:
    """GitHub's filter pattern syntax: `*` (not `/`), `**`, `?` and `+` on the
    preceding character, `[...]` classes, `\\` escapes."""
    out = []
    i = 0
    while i < len(pattern):
        c = pattern[i]
        if pattern.startswith("**", i):
            out.append(".*")
            i += 2
            continue
        if c == "*":
            out.append("[^/]*")
        elif c in "?+":
            out.append(c)
        elif c == "[":
            close = pattern.find("]", i + 1)
            require(close != -1, f"unterminated character class in branch filter {pattern!r}")
            out.append(pattern[i:close + 1])
            i = close + 1
            continue
        elif c == "\\" and i + 1 < len(pattern):
            out.append(re.escape(pattern[i + 1]))
            i += 2
            continue
        else:
            out.append(re.escape(c))
        i += 1
    return re.compile("".join(out))


def filter_matches(patterns, branch: str) -> bool:
    """`branches:` semantics: ordered, a later `!pattern` un-matches."""
    matched = False
    for pattern in as_list(patterns):
        if pattern.startswith("!"):
            if branch_glob(pattern[1:]).fullmatch(branch):
                matched = False
        elif branch_glob(pattern).fullmatch(branch):
            matched = True
    return matched


def triggers_on_branch(on, event: str, branch: str) -> bool:
    """Whether `on` starts a run for `event` on (push) / into (pull request) `branch`.

    Path filters are deliberately ignored: a path-filtered trigger still runs on
    the branch whenever the paths change.
    """
    if isinstance(on, str):
        return on == event
    if isinstance(on, list):
        return event in on
    require(isinstance(on, dict), f"unsupported `on` shape: {on!r}")
    if event not in on:
        return False
    config = on[event]
    if not isinstance(config, dict):
        return True  # `push:` / `pull_request:` with no filter: every branch
    require(
        not ("branches" in config and "branches-ignore" in config),
        f"{event}: `branches` and `branches-ignore` cannot be combined",
    )
    if "branches" in config:
        return filter_matches(config["branches"], branch)
    if "branches-ignore" in config:
        return not any(branch_glob(pattern).fullmatch(branch) for pattern in as_list(config["branches-ignore"]))
    if event == "push" and ("tags" in config or "tags-ignore" in config):
        return False  # a tags-only push filter matches no branch push
    return True


def scratch_parent(root: Path) -> Path:
    parent = Path(os.environ.get("AH_TEST_SCRATCH_DIR") or root / "target" / "agents-branch-ci-contract")
    parent.mkdir(parents=True, exist_ok=True)
    return parent


def check(root: Path, just: str) -> None:
    contract = Contract(root, just)
    try:
        contract.run()
    finally:
        contract.close()


def main(argv: list[str]) -> None:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("just", help="path to the just executable")
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT, help="repository root to check (default: this checkout)")
    args = parser.parse_args(argv)
    check(args.root.resolve(), args.just)
    print("no CI on agents, promotion-PR triggers, gate semantics, shard matrix, integration steps, scripts and Just recipes verified")


if __name__ == "__main__":
    main(sys.argv[1:])
