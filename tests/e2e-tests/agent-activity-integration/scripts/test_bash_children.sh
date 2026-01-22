#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# P9 (Bash): Test script that spawns child processes for interpreter tracing tests.
#
# This script verifies that command tracing can capture processes spawned by Bash
# interpreters using various process creation mechanisms.
#
# Usage:
#     bash test_bash_children.sh [--test-binary PATH]
#
# Arguments:
#     --test-binary PATH: Path to the test-output binary (default: looks in PATH)
#
# The script performs the following tests:
# 1. Direct child commands (echo, true, etc.)
# 2. Pipeline within bash script
# 3. Subshell to test nested process capture
# 4. Command substitution
# 5. Background processes
#
# Each test prints verifiable markers for trace assertions:
#     [bash:PID] marker_name: description
#
# Exit codes:
#     0: All tests completed successfully
#     1: One or more tests failed

set -euo pipefail

# Configuration
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEST_BINARY="${1:-test-output}"
PASSED=0
FAILED=0

# Logging function for verifiable output
log() {
    local marker="$1"
    local message="$2"
    echo "[bash:$$] $marker: $message" >&2
}

# Record test result
record_result() {
    local test_name="$1"
    local success="$2"

    if [ "$success" -eq 0 ]; then
        log "test_pass" "$test_name succeeded"
        ((PASSED++))
    else
        log "test_fail" "$test_name failed"
        ((FAILED++))
    fi
}

# Find test binary
find_test_binary() {
    local name="$1"

    # Check if it's already a path
    if [ -x "$name" ]; then
        echo "$name"
        return
    fi

    # Look in PATH
    if command -v "$name" &>/dev/null; then
        command -v "$name"
        return
    fi

    # Try local build directory
    local local_path="$SCRIPT_DIR/../target/debug/$name"
    if [ -x "$local_path" ]; then
        echo "$local_path"
        return
    fi

    # Return as-is and let commands fail if not found
    echo "$name"
}

# Test 1: Direct child commands
test_direct_children() {
    log "test_start" "direct children test"

    # Run several direct child commands that should be captured
    echo "direct-child-echo-1"
    true
    echo "direct-child-echo-2" >&2
    command -v true > /dev/null && "$(command -v true)"  # Use command -v for portability

    log "test_complete" "direct children finished"
    return 0
}

# Test 2: Pipeline within bash script
test_pipeline() {
    log "test_start" "pipeline test"

    # Create a pipeline - each command should be traced
    echo -e "line1\nline2\nline3" | grep "line" | wc -l > /dev/null

    # Another pipeline with our test binary if available
    if command -v "$TEST_BINARY" &>/dev/null; then
        "$TEST_BINARY" --stdout-lines 3 | head -2 | tail -1 > /dev/null
        log "pipeline_with_test_binary" "completed"
    else
        echo "a b c d" | tr ' ' '\n' | sort | uniq > /dev/null
        log "pipeline_with_builtins" "completed"
    fi

    log "test_complete" "pipeline finished"
    return 0
}

# Test 3: Subshell to test nested process capture
test_subshell() {
    log "test_start" "subshell test"

    # Subshell creates a new process
    (
        log "subshell_start" "inside subshell, pid=$$"
        echo "subshell-echo-1"
        true
        echo "subshell-echo-2" >&2
        log "subshell_end" "subshell complete"
    )

    # Explicit subshell with parentheses
    result=$(
        echo "command-substitution-output"
        true
    )

    log "test_complete" "subshell finished, result='$result'"
    return 0
}

# Test 4: Command substitution
test_command_substitution() {
    log "test_start" "command substitution test"

    # Various forms of command substitution
    local date_output
    date_output=$(date +%s)
    log "date_captured" "timestamp=$date_output"

    local echo_output
    echo_output=$(echo "captured-echo")
    log "echo_captured" "output=$echo_output"

    # Nested command substitution
    local nested
    nested=$(echo "level1-$(echo 'level2')")
    log "nested_captured" "output=$nested"

    log "test_complete" "command substitution finished"
    return 0
}

# Test 5: Background processes
test_background_processes() {
    log "test_start" "background processes test"

    # Spawn background processes and wait for them
    local pids=()

    sleep 0.1 &
    pids+=($!)
    log "background_spawned" "sleep pid=$!"

    true &
    pids+=($!)
    log "background_spawned" "true pid=$!"

    echo "background-echo" > /dev/null &
    pids+=($!)
    log "background_spawned" "echo pid=$!"

    # Wait for all background processes
    local all_success=0
    for pid in "${pids[@]}"; do
        if wait "$pid"; then
            log "background_complete" "pid=$pid succeeded"
        else
            log "background_failed" "pid=$pid failed"
            all_success=1
        fi
    done

    log "test_complete" "background processes finished"
    return $all_success
}

# Test 6: Nested script execution
test_nested_script() {
    log "test_start" "nested script test"

    # Execute an inline script via bash -c
    bash -c '
        echo "nested-script-started" >&2
        echo "nested-script-output"
        true
        echo "nested-script-completed" >&2
    '

    # Source-like execution (but simpler for testing)
    sh -c 'echo "sh-script-output"; true'

    log "test_complete" "nested script finished"
    return 0
}

# Main execution
main() {
    log "script_start" "Bash version $BASH_VERSION"

    # Resolve test binary path
    TEST_BINARY=$(find_test_binary "$TEST_BINARY")
    log "config" "test_binary=$TEST_BINARY"

    # Run all tests, capturing results
    # Note: We use set +e temporarily to allow tests to fail without exiting
    set +e

    test_direct_children
    record_result "direct_children" $?

    test_pipeline
    record_result "pipeline" $?

    test_subshell
    record_result "subshell" $?

    test_command_substitution
    record_result "command_substitution" $?

    test_background_processes
    record_result "background_processes" $?

    test_nested_script
    record_result "nested_script" $?

    set -e

    # Summary
    local total=$((PASSED + FAILED))
    log "script_complete" "passed=$PASSED/$total"

    if [ "$FAILED" -eq 0 ]; then
        log "result" "ALL TESTS PASSED"
        return 0
    else
        log "result" "SOME TESTS FAILED"
        return 1
    fi
}

# Run main if script is executed directly
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
    main "$@"
fi
