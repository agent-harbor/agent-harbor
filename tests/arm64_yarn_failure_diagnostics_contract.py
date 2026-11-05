#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""BPP-M2j: the arm64 Yarn failure diagnostic is present, failure-only and inert.

The three Linux arm64 release jobs end with a silent exit 1 in Yarn's fetch
step (issues/2026-10-08-linux-arm64-release-builds-fail-in-yarns-fetch-step.org).
Until the cause is known, `.github/workflows/release.yml` runs a temporary
diagnostic step after the step that runs their Yarn install. This contract
pins that the step:

* is in exactly the three jobs build-portable-linux-aarch64,
  build-electron-linux-arm64 and build-docker-arm64, once each, in no other
  job of any workflow, and directly after that job's Yarn step, which carries
  `id: arm64-yarn` and keeps its own command, with no `if:` and no
  `continue-on-error`;
* runs only when that step failed
  (`failure() && steps.arm64-yarn.outcome == 'failure'`);
* cannot change the job's result: `continue-on-error: true`, a timeout, no
  `uses:`/`with:`/`env:`, no `${{ }}` expression (so no secret) in its
  script; and the script, EXECUTED here as the runner does (`bash -e`),
  exits 0 with every tool it calls present, and also with every one of them
  failing;
* prints what it is for: each section header, and a kernel log OOM-kill
  line when the kernel log has one.

The executions use stub `sudo`/`dmesg`/`journalctl`/`nproc`/`free`/`swapon`
first on PATH. Justification: the real kernel log of this host is not
guaranteed to be readable or to contain an OOM kill, and the property under
test is the script's handling of each source failing or succeeding, which only
stubs can force. One execution runs with the host's real tools and no stubs.

`mutation_suite` applies regressions to the real workflow and requires the
contract to reject each one. Remove this file together with the step.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
from typing import Any

import yaml


ROOT = Path(__file__).resolve().parents[1]
WORKFLOW_DIR = ROOT / ".github" / "workflows"
RELEASE = "release.yml"

DIAGNOSTIC_NAME = "Diagnose the failed arm64 Yarn install (temporary)"
YARN_STEP_ID = "arm64-yarn"
EXPECTED_IF = "${{ failure() && steps.arm64-yarn.outcome == 'failure' }}"
# Job -> (name of its Yarn step, the command that step must still run).
ARM64_JOBS = {
    "build-portable-linux-aarch64": (
        "Build WebUI CSR assets for embedding",
        "just build-webui-csr-embed",
    ),
    "build-electron-linux-arm64": (
        "Install dependencies",
        "yarn install --inline-builds",
    ),
    "build-docker-arm64": (
        "Build WebUI CSR assets + Docker image",
        "just release-docker-image aarch64",
    ),
}
# Identifies a copy of the diagnostic even under another step name.
KERNEL_LOG_HEADER = "=== kernel log: OOM kills and fatal signals ==="
SECTION_HEADERS = [
    "=== nproc ===",
    "=== free -m ===",
    "=== swapon --show ===",
    "=== OOM kills since boot (/proc/vmstat oom_kill) ===",
    "=== cgroup memory (this step's cgroup and its ancestors) ===",
    KERNEL_LOG_HEADER,
    "/proc/sys/debug/exception-trace: ",
    "=== ulimit -a ===",
]
STUBBED_TOOLS = ["sudo", "dmesg", "journalctl", "nproc", "free", "swapon"]
OOM_LINE = "[Thu Nov  5 22:58:13 2026] Out of memory: Killed process 4242 (node) total-vm:9000000kB"


class ContractError(Exception):
    pass


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def load(text: str, where: str) -> dict[str, Any]:
    try:
        # BaseLoader keeps every scalar a string, exactly as written, and
        # resolves the anchor and its aliases into full step mappings.
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"{where}: invalid YAML: {error}") from error
    require(isinstance(workflow, dict), f"{where}: workflow must be a mapping")
    return workflow


def is_diagnostic(step: Any) -> bool:
    return isinstance(step, dict) and (
        step.get("name") == DIAGNOSTIC_NAME or KERNEL_LOG_HEADER in str(step.get("run", ""))
    )


def write_stub(directory: Path, name: str, body: str) -> None:
    path = directory / name
    path.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def execute(script: str, stubs: dict[str, str] | None) -> str:
    """Run the step's script as the runner does and return its output.

    `shell: bash` makes GitHub run `bash --noprofile --norc -eo pipefail
    {0}` (https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstepsshell).
    """
    with tempfile.TemporaryDirectory(prefix="arm64-yarn-diag-") as tmp:
        tmp_path = Path(tmp)
        script_path = tmp_path / "step.sh"
        script_path.write_text(script, encoding="utf-8")
        env = dict(os.environ)
        if stubs is not None:
            bin_dir = tmp_path / "bin"
            bin_dir.mkdir()
            for name, body in stubs.items():
                write_stub(bin_dir, name, body)
            env["PATH"] = f"{bin_dir}{os.pathsep}{env.get('PATH', '')}"
        bash = shutil.which("bash")
        require(bash is not None, "bash is required to execute the diagnostic")
        result = subprocess.run(
            [bash, "--noprofile", "--norc", "-eo", "pipefail", str(script_path)],
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )
        output = result.stdout + result.stderr
        require(
            result.returncode == 0,
            f"the diagnostic exited {result.returncode} (stubs: {sorted(stubs or {})}):\n{output}",
        )
        for header in SECTION_HEADERS:
            require(header in output, f"the diagnostic did not print {header!r}:\n{output}")
        return output


def check_script(script: str) -> int:
    """Execute the script in each environment; return the number of runs."""
    execute(script, None)
    failing = {name: "exit 1" for name in STUBBED_TOOLS}
    output = execute(script, failing)
    require(
        "(no kernel log readable" in output,
        f"with every kernel log source failing the diagnostic must say so:\n{output}",
    )
    # Only the unprivileged dmesg works: the script must fall through to it,
    # and print the OOM-kill line but not unrelated kernel lines.
    dmesg_only = dict(failing)
    dmesg_only["dmesg"] = f"echo 'unrelated: usb 1-1: new device'; echo '{OOM_LINE}'"
    output = execute(script, dmesg_only)
    require(OOM_LINE in output, f"the kernel log's OOM-kill line was not printed:\n{output}")
    require("usb 1-1" not in output, f"unrelated kernel log lines were printed:\n{output}")
    # `sudo -n dmesg` works and is preferred.
    via_sudo = dict(failing)
    via_sudo["sudo"] = f'[ "$1" = -n ] && [ "$2" = dmesg ] && echo \'{OOM_LINE}\''
    output = execute(script, via_sudo)
    require(OOM_LINE in output, f"`sudo -n dmesg` output was not used:\n{output}")
    return 4


def validate(workflows: dict[str, str]) -> int:
    seen: dict[str, int] = {}
    script: str | None = None
    for file_name, text in sorted(workflows.items()):
        workflow = load(text, file_name)
        jobs = workflow.get("jobs") or {}
        require(isinstance(jobs, dict), f"{file_name}: jobs must be a mapping")
        for job_id, job in jobs.items():
            steps = (job or {}).get("steps") or []
            positions = [index for index, step in enumerate(steps) if is_diagnostic(step)]
            if not positions:
                continue
            where = f"{file_name} {job_id}"
            require(
                file_name == RELEASE and job_id in ARM64_JOBS,
                f"{where}: the arm64 Yarn diagnostic belongs only in {sorted(ARM64_JOBS)}",
            )
            require(len(positions) == 1, f"{where}: the diagnostic must appear exactly once")
            seen[job_id] = positions[0]
            require(
                "continue-on-error" not in job,
                f"{where}: the job must not set continue-on-error (it would change its result)",
            )
            position = positions[0]
            require(position > 0, f"{where}: the diagnostic cannot be the first step")
            yarn_step = steps[position - 1]
            yarn_name, yarn_command = ARM64_JOBS[job_id]
            require(
                yarn_step.get("name") == yarn_name,
                f"{where}: the diagnostic must directly follow {yarn_name!r}",
            )
            require(
                yarn_step.get("id") == YARN_STEP_ID,
                f"{where}: {yarn_name!r} must carry id {YARN_STEP_ID}",
            )
            require(
                yarn_command in yarn_step.get("run", ""),
                f"{where}: {yarn_name!r} must still run {yarn_command!r}",
            )
            for key in ("if", "continue-on-error"):
                require(key not in yarn_step, f"{where}: {yarn_name!r} must not gain {key!r}")
            ids = [step.get("id") for step in steps if isinstance(step, dict)]
            require(ids.count(YARN_STEP_ID) == 1, f"{where}: id {YARN_STEP_ID} must be unique")

            step = steps[position]
            require(step.get("if") == EXPECTED_IF, f"{where}: the diagnostic must use if: {EXPECTED_IF}")
            require(
                step.get("continue-on-error") == "true",
                f"{where}: the diagnostic must set continue-on-error: true",
            )
            timeout = step.get("timeout-minutes", "")
            require(
                timeout.isdigit() and 0 < int(timeout) <= 10,
                f"{where}: the diagnostic needs a timeout of at most 10 minutes",
            )
            require(step.get("shell") == "bash", f"{where}: the diagnostic must use shell: bash")
            for key in ("uses", "with", "env"):
                require(key not in step, f"{where}: the diagnostic must not have {key!r}")
            run = step.get("run", "")
            require("${{" not in run, f"{where}: the diagnostic script must hold no expression")
            require(
                run.lstrip().startswith("set +e"),
                f"{where}: the diagnostic script must start with set +e",
            )
            require(
                run.rstrip().endswith("exit 0"),
                f"{where}: the diagnostic script must end with exit 0",
            )
            if script is None:
                script = run
            require(run == script, f"{where}: the three diagnostics must be the same step")
    require(
        set(seen) == set(ARM64_JOBS),
        f"the diagnostic is missing from {sorted(set(ARM64_JOBS) - set(seen))}",
    )
    assert script is not None
    return check_script(script)


def mutation_suite(workflows: dict[str, str]) -> int:
    release = workflows[RELEASE]

    def mutate(old: str, new: str, count: int = 1) -> dict[str, str]:
        require(old in release, f"mutation anchor not found: {old!r}")
        return {**workflows, RELEASE: release.replace(old, new, count)}

    alias = "      - *arm64-yarn-failure-diagnostics\n"
    x64_anchor = "      - name: Build Electron Linux x64 packages\n"
    mutations = {
        "diagnostic removed from one job": mutate(alias, ""),
        "diagnostic added to an x64 job": mutate(x64_anchor, alias + "\n" + x64_anchor),
        "runs on success too": mutate(
            "if: ${{ failure() && steps.arm64-yarn.outcome == 'failure' }}",
            "if: ${{ always() }}",
        ),
        "runs after any failure": mutate(
            "if: ${{ failure() && steps.arm64-yarn.outcome == 'failure' }}",
            "if: ${{ failure() }}",
        ),
        "can fail the job": mutate("        continue-on-error: true\n", ""),
        "no timeout": mutate("        timeout-minutes: 5\n", ""),
        "script stops at the first error": mutate("          set +e\n", ""),
        "script exit status leaks": mutate(
            "          exit 0\n\n      - name: Build portable agentharborfs-fuse binary",
            "          false\n\n      - name: Build portable agentharborfs-fuse binary",
        ),
        "a tool's failure fails the step": mutate(
            "          echo \"=== ulimit -a ===\"; ulimit -a || true\n          exit 0\n",
            "          echo \"=== ulimit -a ===\"; ulimit -a || true\n          set -e; nproc\n          exit 0\n",
        ),
        "script reads a secret": mutate(
            "          set +e\n",
            "          set +e\n          echo \"${{ secrets.ATTIC_PULL_TOKEN }}\"\n",
        ),
        "Yarn step id dropped": mutate("        id: arm64-yarn\n        run: just release-docker-image", "        run: just release-docker-image"),
        "Yarn step made to tolerate failure": mutate(
            "        id: arm64-yarn\n        run: just build-webui-csr-embed\n",
            "        id: arm64-yarn\n        continue-on-error: true\n        run: just build-webui-csr-embed\n",
        ),
        "kernel log OOM lines no longer matched": mutate(
            "'out of memory|oom-kill|oom_reaper|killed process|segfault|unhandled|bus error'",
            "'segfault|unhandled|bus error'",
        ),
        "no unprivileged dmesg fallback": mutate(
            "            dmesg -T 2>/dev/null && return 0\n", ""
        ),
        "job tolerates failure": mutate(
            "  build-docker-arm64:\n    name: Build Docker image (arm64)\n",
            "  build-docker-arm64:\n    name: Build Docker image (arm64)\n    continue-on-error: true\n",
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
    workflows = {
        path.name: path.read_text(encoding="utf-8")
        for path in sorted(WORKFLOW_DIR.glob("*.yml"))
    }
    executions = validate(workflows)
    rejected = mutation_suite(workflows)
    print(
        f"the arm64 Yarn failure diagnostic is in exactly {len(ARM64_JOBS)} jobs, "
        f"failure-only and inert; {executions} executions exit 0; "
        f"{rejected} negative mutations rejected"
    )
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except ContractError as error:
        print(f"contract failure: {error}", file=sys.stderr)
        sys.exit(1)
