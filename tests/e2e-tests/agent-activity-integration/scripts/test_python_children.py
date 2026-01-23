#!/usr/bin/env python3
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""P9 (Python): Test script that spawns child processes for interpreter tracing tests.

This script verifies that command tracing can capture processes spawned by Python
interpreters using various subprocess mechanisms.

Usage:
    python3 test_python_children.py [--test-binary PATH]

Arguments:
    --test-binary PATH: Path to the test-output binary (default: looks in PATH)

The script performs the following tests:
1. Direct subprocess via subprocess.run()
2. Nested shell that runs commands
3. subprocess.Popen with communication

Each test prints verifiable markers for trace assertions:
    [python:PID] marker_name: description

Exit codes:
    0: All child processes completed successfully
    1: One or more child processes failed
"""

import argparse
import os
import subprocess
import sys
import shutil


def log(marker: str, message: str) -> None:
    """Print a verifiable marker for trace assertions."""
    print(f"[python:{os.getpid()}] {marker}: {message}", file=sys.stderr, flush=True)


def find_test_binary(name: str, override_path: str | None = None) -> str:
    """Find a test binary, either from override path or PATH."""
    if override_path:
        return override_path

    # Look in PATH
    binary = shutil.which(name)
    if binary:
        return binary

    # Fallback to current directory
    local_path = os.path.join(os.path.dirname(__file__), '..', 'target', 'debug', name)
    if os.path.exists(local_path):
        return local_path

    return name  # Let the shell try to find it


def test_subprocess_run(test_binary: str) -> bool:
    """Test direct subprocess via subprocess.run()."""
    log("test_start", "subprocess.run() test")

    try:
        result = subprocess.run(
            [test_binary, "--stdout", "child-via-subprocess-run"],
            capture_output=True,
            text=True,
            check=False,
        )
        log("subprocess_run_complete", f"exit_code={result.returncode}")

        if result.returncode == 0:
            log("test_pass", "subprocess.run() succeeded")
            return True
        else:
            log("test_fail", f"subprocess.run() failed: {result.stderr}")
            return False

    except Exception as e:
        log("test_error", f"subprocess.run() exception: {e}")
        return False


def test_nested_shell() -> bool:
    """Test nested shell that runs commands."""
    log("test_start", "nested shell test")

    # Run a shell script that itself spawns processes
    # This tests that the shim propagates through shell invocations
    shell_script = """
echo "shell-started"
echo "shell-subprocess-1" >&2
echo "shell-subprocess-2"
true
echo "shell-completed"
"""

    try:
        result = subprocess.run(
            ["sh", "-c", shell_script],
            capture_output=True,
            text=True,
            check=False,
        )
        log("nested_shell_complete", f"exit_code={result.returncode}")

        if result.returncode == 0:
            log("test_pass", "nested shell succeeded")
            return True
        else:
            log("test_fail", f"nested shell failed: {result.stderr}")
            return False

    except Exception as e:
        log("test_error", f"nested shell exception: {e}")
        return False


def test_popen_communication(test_binary: str) -> bool:
    """Test subprocess.Popen with stdin communication."""
    log("test_start", "Popen communication test")

    try:
        # Use test-pipeline-filter to test stdin/stdout piping
        # If it's not available, use cat as fallback
        filter_binary = shutil.which("test-pipeline-filter")
        if filter_binary:
            proc = subprocess.Popen(
                [filter_binary, "--prefix", "POPEN: "],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
        else:
            # Fallback to cat for basic test
            proc = subprocess.Popen(
                ["cat"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )

        # Send input and collect output
        stdout, stderr = proc.communicate(input="line1\nline2\nline3\n", timeout=5)
        log("popen_complete", f"exit_code={proc.returncode}")

        if proc.returncode == 0:
            log("test_pass", f"Popen succeeded, output_lines={len(stdout.splitlines())}")
            return True
        else:
            log("test_fail", f"Popen failed: {stderr}")
            return False

    except subprocess.TimeoutExpired:
        log("test_error", "Popen timed out")
        proc.kill()
        return False
    except Exception as e:
        log("test_error", f"Popen exception: {e}")
        return False


def test_multiple_sequential_children() -> bool:
    """Test spawning multiple children sequentially for deterministic ordering."""
    log("test_start", "sequential children test")

    try:
        # Spawn multiple echo commands sequentially (wait for each before starting the next)
        # This ensures deterministic ordering in UI snapshots
        all_success = True
        for i in range(3):
            proc = subprocess.Popen(
                ["echo", f"sequential-child-{i}"],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            log("child_spawned", f"sequential child {i}, pid={proc.pid}")

            # Wait for this child to complete before spawning the next
            proc.wait()
            if proc.returncode != 0:
                log("child_failed", f"sequential child {i} failed")
                all_success = False
            else:
                log("child_complete", f"sequential child {i} succeeded")

        if all_success:
            log("test_pass", "all sequential children succeeded")
            return True
        else:
            log("test_fail", "some sequential children failed")
            return False

    except Exception as e:
        log("test_error", f"sequential children exception: {e}")
        return False


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Test Python interpreter child process spawning for trace verification"
    )
    parser.add_argument(
        "--test-binary",
        help="Path to test-output binary (default: look in PATH)",
        default=None,
    )
    args = parser.parse_args()

    log("script_start", f"Python version {sys.version_info.major}.{sys.version_info.minor}")

    # Find test binary
    test_binary = find_test_binary("test-output", args.test_binary)
    log("config", f"test_binary={test_binary}")

    # Run all tests
    results = []

    results.append(("subprocess_run", test_subprocess_run(test_binary)))
    results.append(("nested_shell", test_nested_shell()))
    results.append(("popen_communication", test_popen_communication(test_binary)))
    results.append(("sequential_children", test_multiple_sequential_children()))

    # Summary
    passed = sum(1 for _, success in results if success)
    total = len(results)
    log("script_complete", f"passed={passed}/{total}")

    if passed == total:
        log("result", "ALL TESTS PASSED")
        return 0
    else:
        failed_tests = [name for name, success in results if not success]
        log("result", f"SOME TESTS FAILED: {', '.join(failed_tests)}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
