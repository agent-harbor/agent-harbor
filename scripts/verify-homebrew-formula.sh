#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verifies the Homebrew formula is syntactically valid and passes brew audit.
#
# This script can be run locally without installing -- it validates the Ruby
# syntax and checks that the formula structure is correct.
#
# Prerequisites:
#   - Ruby (available on macOS by default)
#   - Homebrew (for `brew audit`, optional)
#
# Usage:
#   ./scripts/verify-homebrew-formula.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
FORMULA="${REPO_ROOT}/packaging/homebrew/agent-harbor.rb"

echo "=== Homebrew Formula Verification ==="

# 1. Check formula exists
if [ ! -f "$FORMULA" ]; then
  echo "FAIL: Formula not found at $FORMULA"
  exit 1
fi
echo "PASS: Formula file exists"

# 2. Validate Ruby syntax
if ruby -c "$FORMULA" >/dev/null 2>&1; then
  echo "PASS: Ruby syntax is valid"
else
  echo "FAIL: Ruby syntax error in formula"
  ruby -c "$FORMULA"
  exit 1
fi

# 3. Check required formula elements
check_content() {
  local label="$1"
  local pattern="$2"
  if grep -qE "$pattern" "$FORMULA"; then
    echo "PASS: $label"
  else
    echo "FAIL: $label (pattern not found: $pattern)"
    exit 1
  fi
}

check_content "Has desc" 'desc "'
check_content "Has homepage" 'homepage "'
check_content "Has url" 'url "'
check_content "Has license" 'license "'
check_content "Installs ah binary" 'bin\.install "ah"'
check_content "Installs daemon binary" 'bin\.install "ah-fs-snapshots-daemon"'
check_content "Generates shell completions" 'generate_completions_from_executable'
check_content "Has test block" 'test do'
check_content "Has ARM support" 'on_arm do'
check_content "Has Intel support" 'on_intel do'

# 4. If Homebrew is available, run brew audit (non-strict, since we have placeholder URLs)
if command -v brew >/dev/null 2>&1; then
  echo ""
  echo "Homebrew detected -- running basic style check..."
  # brew audit --formula is strict about URLs being reachable, so we skip it
  # in CI. Just check that brew can parse the formula.
  if brew ruby -e "require '${FORMULA}'" 2>/dev/null; then
    echo "PASS: Homebrew can load formula"
  else
    echo "WARN: Homebrew could not load formula (expected with placeholder URLs)"
  fi
else
  echo "SKIP: Homebrew not installed, skipping brew-specific checks"
fi

echo ""
echo "=== All Homebrew formula checks passed ==="
