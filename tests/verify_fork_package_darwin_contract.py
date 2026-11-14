#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Pin the safety properties of verify-fork-package-darwin.yml.

The workflow is a one-shot, build-only verification dispatched by hand. What
must not regress: it stays read-only and secret-free, it runs on the
organisation's own Apple-silicon runners (CI Workflow Standards), it has a hard
timeout, inputs reach the shell only through `env:`, and the check on the
platform and on the reported version cannot be dropped. The real build is
proved by dispatching the workflow, not here.
"""

from __future__ import annotations

from pathlib import Path
import re
import sys

import yaml

ROOT = Path(__file__).resolve().parents[1]
PATH = ROOT / ".github" / "workflows" / "verify-fork-package-darwin.yml"
MAC_RUNNER = ["self-hosted", "nix-darwin", "aarch64-darwin"]


def check(text: str) -> list[str]:
    """Return every violated property of the workflow text."""
    problems: list[str] = []
    doc = yaml.safe_load(text)
    on = doc.get(True, doc.get("on"))  # YAML 1.1 reads a bare `on` as True
    if set(on) != {"workflow_dispatch"}:
        problems.append(f"only workflow_dispatch may trigger it, got {sorted(on)}")
    inputs = on["workflow_dispatch"]["inputs"]
    if inputs["system"].get("options") != ["aarch64-darwin"]:
        problems.append("input `system` must offer only aarch64-darwin")
    if doc.get("permissions") != {"contents": "read"}:
        problems.append("workflow permissions must be exactly contents: read")
    jobs = doc["jobs"]
    if list(jobs) != ["build"]:
        problems.append(f"expected exactly the job `build`, got {list(jobs)}")
    job = jobs["build"]
    if job.get("runs-on") != MAC_RUNNER:
        problems.append(f"runs-on must be {MAC_RUNNER}, got {job.get('runs-on')!r}")
    if job.get("permissions") != {"contents": "read"}:
        problems.append("job permissions must be exactly contents: read")
    timeout = job.get("timeout-minutes")
    if not isinstance(timeout, int) or not 0 < timeout <= 120:
        problems.append(f"timeout-minutes must be a bound of at most 120, got {timeout!r}")
    if "secrets." in text or "GITHUB_TOKEN" in text:
        problems.append("no secrets may be referenced")
    if "pull_request_target" in text:
        problems.append("pull_request_target is forbidden")
    steps = job["steps"]
    if len(steps) != 1:
        problems.append("expected a single build step")
    for step in steps:
        if "uses" in step:
            problems.append(f"no third-party action expected, got {step['uses']}")
        run = step.get("run", "")
        if "${{" in run:
            problems.append("expression interpolated into a script; use env:")
        env = step.get("env", {})
        for name, expr in {
            "REV": "${{ inputs.rev }}",
            "SYSTEM": "${{ inputs.system }}",
            "EXPECTED_VERSION": "${{ inputs.expected_version }}",
        }.items():
            if env.get(name) != expr:
                problems.append(f"env {name} must be {expr}")
        for needle, why in {
            "uname -sm": "log the platform",
            '"Darwin arm64"': "refuse a non-arm64 Darwin runner",
            "builtins.currentSystem": "ask Nix for its platform",
            "--no-link": "build only, no result link",
            "--print-out-paths": "print the store path",
            "pkgs.agent-harbor": "build the agent-harbor package",
            "-x \"${out}/bin/ah\"": "require the ah binary",
            "--version": "run ah --version",
            "grep -Eq": "fail unless the version is reported",
            "[0-9a-f]{40}": "validate the commit id",
        }.items():
            if needle not in run:
                problems.append(f"build step must {why} (missing {needle!r})")
        if re.search(r"min-free|max-free|--option|NIX_CONFIG", run):
            problems.append("no Nix garbage-collection or option overrides")
        if re.search(r"nix (profile|run|shell|develop|copy|store gc)|nixos-rebuild|darwin-rebuild", run):
            problems.append("build only: no installation or configuration change")
    return problems


def self_test(text: str) -> list[str]:
    """Each mutation of a good workflow must be reported; returns the misses."""
    mutations = {
        "extra trigger": ("on:\n  workflow_dispatch:", "on:\n  push:\n  workflow_dispatch:"),
        "write permission": ("    permissions:\n      contents: read", "    permissions:\n      contents: write"),
        "hosted runner": ("[self-hosted, nix-darwin, aarch64-darwin]", "macos-latest"),
        "no timeout": ("timeout-minutes: 90", "timeout-minutes: 0"),
        "rev interpolated": ('if [[ ! "${REV}"', 'if [[ ! "${{ inputs.rev }}"'),
        "version check dropped": ("grep -Eq", "grep -E"),
        "platform check dropped": ('"Darwin arm64"', '"Darwin"'),
        "gc disabled": ("nix --version", "nix --version --option min-free 0"),
    }
    misses = []
    for name, (old, new) in mutations.items():
        if text.count(old) < 1:
            misses.append(f"{name}: pattern absent, update the self-test")
            continue
        if not check(text.replace(old, new, 1)):
            misses.append(f"{name}: not detected")
    return misses


def main() -> int:
    text = PATH.read_text()
    problems = check(text) + self_test(text)
    for problem in problems:
        print(f"FAIL: {problem}", file=sys.stderr)
    if not problems:
        print("verify-fork-package-darwin.yml contract holds")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
