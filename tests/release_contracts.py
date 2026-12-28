#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Run the contract tests of the release workflows (`just test-release-contracts`).

CI runs nearly all of these tests, in separate steps of ci.yml, but only for a
pull request into `dev`, in the merge queue and by hand. A release is often
prepared, and tried as a dry run, on a branch without CI, where a contract that
a workflow edit broke stays unseen until the promotion. This runs them at once,
before the dry run (docs/Release-Checklist.md, "Dry-Run Mode").

A file in tests/ that names release.yml or publish-release.yml, or that lists
the workflows by pattern, must be in TESTS or, with the reason, in ELSEWHERE.
Otherwise nothing runs and the exit status is 2; CI checks the same through
tests/release_publish_order_contract.py. A test that reads a release workflow
only through another module is not found this way, and is added by hand.

A test's skipped cases are shown beside its result: a skip is not a pass.

Exit status: 0 all passed, 1 a test failed, 2 the lists are wrong.
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
TESTS_DIR = ROOT / "tests"
TIMEOUT_SECONDS = 900

TESTS = (
    "arm64_release_parallelism_contract.py",
    "attic_workflow_contract.py",
    "build-signed-linux-repos-test",
    "check_nfpm_packages_test.py",
    "collect_electron_artifacts_test.py",
    "devops_modules_ci_contract.py",
    "electron_app_stamp_check_test.py",
    "electron_build_contract.py",
    "electron_build_outputs_test.py",
    "electron_linux_release_channels.py",
    "end_user_docker_image_discontinued_test.py",
    "homebrew_formula_retired_test.py",
    "install-script-ci-contract-test",
    "install-script-release-contract-test",
    "install_script_distro_schedule_contract.py",
    "install_script_publish_order_contract.py",
    "lightweight_packages_release_channel_test.py",
    "linux_portable_release_publishing_test.py",
    "linux_repo_signing_contract.py",
    "macos_claude_code_acp_contract.py",
    "macos_fleet_signing_contract_test.py",
    "macos_release_codex_contract.py",
    "macos_release_entitlements_contract_test.py",
    "macos_release_helper_entitlements_contract_test.py",
    "macos_signing_window_contract.py",
    "nix_bundler_release_outputs_test.py",
    "portable-linux-tarball-contents-test",
    "private_submodule_checkout_contract.py",
    "public-channels-workflow-contract-test",
    "publish_release_workflow_contract.py",
    "release-linux-repo-packages-test",
    "release-shell-tools-test",
    "release_channel_ancestry_contract.py",
    "release_engine_siblings_contract.py",
    "release_fleet_names_test.py",
    "release_linux_arm64_skip_contract.py",
    "release_publish_order_contract.py",
    "release_publishing_scope_contract.py",
    "release_runs_on_nixos_contract.py",
    "release_tarball_names_contract.py",
    # Runs the release jobs' `just` steps with the tools a release runner has.
    "runner_tool_fallbacks_contract.py",
    # Reads the Windows upload scripts release.yml calls, not the workflow.
    "windows-release-publishing-test",
    "windows_signing_contract_test.py",
    "windows_update_contract_test.py",
    "windows_update_publish_test",
    "workflow_action_pins_contract.py",
    "workflow_reprobuild_paths_contract.py",
)

# Without it, this test also runs a real build, which needs the JS dependencies.
ARGUMENTS = {"electron_build_outputs_test.py": ["--contract-only"]}

# Tests that name a release workflow and are not run here.
ELSEWHERE = {
    "agents_branch_ci_contract.py": "about which branches ci.yml and the other gates run for",
    "agents_branch_ci_contract_mutations.py": "a module of agents_branch_ci_contract.py, about ci.yml",
    "darwin-devshell-eval-test": "evaluates the flake, which takes minutes",
    "nix_flake_output_contract.py": "about the flake's outputs",
    "nix_gc_roots_test.py": "takes minutes, on the real Nix store",
    "portable-linux-aarch64-eval-test": "evaluates the flake, which takes minutes",
    "public_pages_stale_routes_test.py": "about the public documentation",
    "release-channel-ancestry-contract-test": "runs release_channel_ancestry_contract.py",
    "windows_ci_same_commit_concurrency_contract.py": "about ci.yml",
    "windows_rust_target_std_contract.py": "expected to fail until the arm64 Windows toolchain is published",
}

NAMES_A_RELEASE_WORKFLOW = re.compile(r"(?<![\w-])(?:publish-)?release\.yml")
# `(ROOT / ".github/workflows").glob("*.yml")`, `WORKFLOW_DIR.glob(...)`, ...
LISTS_THE_WORKFLOWS = re.compile(r"workflow[\w\"')]*\.glob\(", re.IGNORECASE)
# `SKIP case: why`, and unittest's `OK (skipped=3)`.
SKIPPED = re.compile(r"^\s*SKIP\b.*|\bskipped=\d+", re.MULTILINE)


def list_errors(tests_dir: Path = TESTS_DIR) -> list[str]:
    """What is wrong with TESTS and ELSEWHERE for the files in ``tests_dir``."""
    errors = [f"{name}: listed, but not in tests/" for name in (*TESTS, *ELSEWHERE) if not (tests_dir / name).is_file()]
    errors += [f"{name}: in both TESTS and ELSEWHERE" for name in TESTS if name in ELSEWHERE]
    for path in sorted(tests_dir.iterdir()):
        if path.name in (*TESTS, *ELSEWHERE, Path(__file__).name) or not path.is_file():
            continue
        if not path.name.endswith((".py", "-test", "_test")):
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        if NAMES_A_RELEASE_WORKFLOW.search(text) or LISTS_THE_WORKFLOWS.search(text):
            errors.append(f"{path.name}: reads a release workflow; add it to TESTS, or to ELSEWHERE with the reason")
    return errors


def run_one(name: str, log_dir: Path) -> tuple[str, bool, float, Path]:
    log = log_dir / f"{name}.log"
    # A git hook exports GIT_DIR, GIT_INDEX_FILE and others, which would point
    # the tests' own throwaway repositories at this one.
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_") or k.startswith("GIT_CONFIG")}
    interpreter = [sys.executable] if name.endswith(".py") else ["bash"]
    start = time.monotonic()
    with log.open("w", encoding="utf-8") as out:
        try:
            status = subprocess.run(
                [*interpreter, str(TESTS_DIR / name), *ARGUMENTS.get(name, [])],
                cwd=ROOT, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT,
                timeout=TIMEOUT_SECONDS,
            ).returncode
        except subprocess.TimeoutExpired:
            out.write(f"\nno result after {TIMEOUT_SECONDS} s\n")
            status = -1
    return name, status == 0, time.monotonic() - start, log


def main() -> int:
    errors = list_errors()
    if errors:
        print("tests/release_contracts.py: its lists are wrong, nothing was run:", file=sys.stderr)
        for error in errors:
            print(f"  {error}", file=sys.stderr)
        return 2

    base = Path(os.environ.get("AH_TEST_LOG_DIR") or ROOT / ".result" / "test-logs")
    base.mkdir(parents=True, exist_ok=True)
    log_dir = Path(tempfile.mkdtemp(prefix="release-contracts-", dir=base))
    failed = []
    with_skips = 0
    # Several of the tests start processes of their own, so few at a time.
    with ThreadPoolExecutor(max_workers=min(6, os.cpu_count() or 1)) as pool:
        for name, passed, seconds, log in pool.map(lambda n: run_one(n, log_dir), TESTS):
            print(f"{'PASS' if passed else 'FAIL'} {name} ({seconds:.0f} s)", flush=True)
            skips = SKIPPED.findall(log.read_text(encoding="utf-8", errors="replace"))
            with_skips += bool(skips)
            for skip in skips:
                print(f"     {skip.strip()}", flush=True)
            if not passed:
                failed.append((name, log))
    for name, log in failed:
        print(f"\n--- {name}: end of {log}")
        print("\n".join(log.read_text(encoding="utf-8", errors="replace").splitlines()[-15:]))
    print(f"\n{len(TESTS) - len(failed)} of {len(TESTS)} release contract tests passed, "
          f"{with_skips} test(s) skipped something; logs: {log_dir}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
