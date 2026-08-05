#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the devshell spell-driver setup helper."""

from __future__ import annotations

import concurrent.futures
import os
import subprocess
import sys
import tempfile
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[1]
TARGET_DIR = Path(os.environ["CARGO_TARGET_DIR"]) if os.environ.get("CARGO_TARGET_DIR") else (REPO_ROOT / "target")
SCRIPT = REPO_ROOT / "scripts" / "setup-git-spell-driver.py"
LOG_DIR = TARGET_DIR / "test-logs"
EXPECTED_DRIVER = "python3 scripts/merge-spell-dicts.py %O %A %B %P"


class TestFailure(AssertionError):
    """Raised when a standalone regression test fails."""


def append_log(log_path: Path, text: str) -> None:
    with log_path.open("a", encoding="utf-8") as handle:
        handle.write(text)
        if text and not text.endswith("\n"):
            handle.write("\n")


def run_command(log_path: Path, cwd: Path, *args: str) -> subprocess.CompletedProcess[str]:
    append_log(log_path, f"$ {' '.join(args)}")
    result = subprocess.run(
        args,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    append_log(log_path, result.stdout)
    append_log(log_path, result.stderr)
    append_log(log_path, f"exit={result.returncode}")
    return result


def assert_success(result: subprocess.CompletedProcess[str], log_path: Path) -> None:
    if result.returncode != 0:
        raise TestFailure(
            f"command failed with status {result.returncode}; log={log_path}"
        )


def git_config(log_path: Path, repo: Path, key: str) -> str:
    result = run_command(log_path, repo, "git", "config", "--local", "--get", key)
    assert_success(result, log_path)
    return result.stdout.strip()


def test_concurrent_setup_serializes_git_config(log_path: Path) -> None:
    with tempfile.TemporaryDirectory(prefix="ah-spell-driver-test-") as tmp:
        repo = Path(tmp)
        assert_success(run_command(log_path, repo, "git", "init"), log_path)

        def run_setup(index: int) -> int:
            result = run_command(log_path, repo, sys.executable, str(SCRIPT))
            append_log(log_path, f"worker={index} status={result.returncode}")
            return result.returncode

        with concurrent.futures.ThreadPoolExecutor(max_workers=12) as executor:
            statuses = list(executor.map(run_setup, range(24)))

        if any(status != 0 for status in statuses):
            raise TestFailure(f"setup statuses were not all successful: {statuses}")

        name = git_config(log_path, repo, "merge.spell-dict.name")
        driver = git_config(log_path, repo, "merge.spell-dict.driver")
        if name != "Spell dictionary merge driver":
            raise TestFailure(f"unexpected merge driver name: {name!r}")
        if driver != EXPECTED_DRIVER:
            raise TestFailure(f"unexpected merge driver command: {driver!r}")


def test_justfile_recipe_uses_locked_helper(log_path: Path) -> None:
    justfile = (REPO_ROOT / "Justfile").read_text(encoding="utf-8")
    recipe = "setup-git-spell:\n    ./scripts/setup-git-spell-driver.py"
    append_log(log_path, f"checking Justfile recipe: {recipe}")
    if recipe not in justfile:
        raise TestFailure("setup-git-spell recipe does not call the locked helper")


def main() -> int:
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    log_path = LOG_DIR / f"setup-git-spell-driver-{os.getpid()}.log"
    try:
        test_concurrent_setup_serializes_git_config(log_path)
        test_justfile_recipe_uses_locked_helper(log_path)
    except Exception as exc:  # noqa: BLE001 - standalone test must report log path.
        size = log_path.stat().st_size if log_path.exists() else 0
        print(f"FAILED: {exc}", file=sys.stderr)
        print(f"log={log_path} size={size}", file=sys.stderr)
        return 1

    print("test_setup_git_spell_driver: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
