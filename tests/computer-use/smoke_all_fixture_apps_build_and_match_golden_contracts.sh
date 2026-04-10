#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: verify that all computer-use fixture applications have the
# expected source files and that every golden contract is well-formed JSON
# that conforms to the golden-contract schema.
#
# Run inside the Nix dev shell (just computer-use-fixtures-smoke).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
FIXTURES="$REPO_ROOT/fixtures/computer-use"
SCHEMA="$FIXTURES/golden-contract.schema.json"

pass=0
fail=0
skip=0

check_file_exists() {
  local label="$1"
  local path="$2"
  if [[ -f "$path" ]]; then
    echo "  PASS  $label"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label  (file not found: $path)"
    fail=$((fail + 1))
  fi
}

check_valid_json() {
  local label="$1"
  local path="$2"
  if jq empty "$path" 2>/dev/null; then
    echo "  PASS  $label"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label  (invalid JSON: $path)"
    fail=$((fail + 1))
  fi
}

# Validate a golden contract against the schema by checking required fields.
# We use jq rather than a full JSON-Schema validator to keep dependencies minimal.
check_golden_contract() {
  local label="$1"
  local path="$2"
  local errors=""

  # Required top-level keys
  for key in '."$schema"' '.fixture' '.platform' '.version' '.tree' '.requiredRoles' '.requiredStates'; do
    if [[ "$(jq "$key" "$path" 2>/dev/null)" == "null" ]]; then
      errors+="  missing key: $key\n"
    fi
  done

  # Schema value must match
  local schema_val
  schema_val="$(jq -r '."$schema"' "$path" 2>/dev/null)"
  if [[ "$schema_val" != "golden-contract-schema" ]]; then
    errors+="  \$schema must be 'golden-contract-schema', got '$schema_val'\n"
  fi

  # Tree must have role and name
  for key in '.tree.role' '.tree.name'; do
    if [[ "$(jq "$key" "$path" 2>/dev/null)" == "null" ]]; then
      errors+="  missing tree key: $key\n"
    fi
  done

  # requiredRoles and requiredStates must be non-empty arrays
  for key in '.requiredRoles' '.requiredStates'; do
    local len
    len="$(jq "$key | length" "$path" 2>/dev/null)"
    if [[ "$len" == "0" || "$len" == "null" ]]; then
      errors+="  $key must be a non-empty array\n"
    fi
  done

  if [[ -z "$errors" ]]; then
    echo "  PASS  $label"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label"
    printf "%b" "$errors"
    fail=$((fail + 1))
  fi
}

echo "=== Computer-Use Fixture Apps & Golden Contracts Smoke Test ==="
echo ""

# --- Schema file ---
echo "-- Schema --"
check_file_exists "golden-contract.schema.json exists" "$SCHEMA"
check_valid_json "golden-contract.schema.json is valid JSON" "$SCHEMA"
echo ""

# --- Electron fixture (shared, cross-platform) ---
echo "-- Electron fixture --"
check_file_exists "electron/package.json" "$FIXTURES/electron/package.json"
check_file_exists "electron/main.js" "$FIXTURES/electron/main.js"
check_file_exists "electron/index.html" "$FIXTURES/electron/index.html"
check_file_exists "electron/golden-contract.json" "$FIXTURES/electron/golden-contract.json"
check_valid_json "electron/golden-contract.json valid JSON" "$FIXTURES/electron/golden-contract.json"
check_golden_contract "electron/golden-contract.json schema" "$FIXTURES/electron/golden-contract.json"

# Validate main.js is syntactically valid JavaScript
if node --check "$FIXTURES/electron/main.js" 2>/dev/null; then
  echo "  PASS  electron/main.js syntax check"
  pass=$((pass + 1))
else
  echo "  FAIL  electron/main.js syntax check"
  fail=$((fail + 1))
fi
echo ""

# --- GTK fixture (Linux) ---
echo "-- GTK fixture --"
check_file_exists "gtk/fixture.py" "$FIXTURES/gtk/fixture.py"
check_file_exists "gtk/golden-contract.json" "$FIXTURES/gtk/golden-contract.json"
check_valid_json "gtk/golden-contract.json valid JSON" "$FIXTURES/gtk/golden-contract.json"
check_golden_contract "gtk/golden-contract.json schema" "$FIXTURES/gtk/golden-contract.json"

# Validate fixture.py is syntactically valid Python
if python3 -c "import py_compile; py_compile.compile('$FIXTURES/gtk/fixture.py', doraise=True)" 2>/dev/null; then
  echo "  PASS  gtk/fixture.py syntax check"
  pass=$((pass + 1))
else
  echo "  FAIL  gtk/fixture.py syntax check"
  fail=$((fail + 1))
fi
echo ""

# --- AppKit fixture (macOS) ---
echo "-- AppKit fixture --"
check_file_exists "appkit/fixture.swift" "$FIXTURES/appkit/fixture.swift"
check_file_exists "appkit/golden-contract.json" "$FIXTURES/appkit/golden-contract.json"
check_valid_json "appkit/golden-contract.json valid JSON" "$FIXTURES/appkit/golden-contract.json"
check_golden_contract "appkit/golden-contract.json schema" "$FIXTURES/appkit/golden-contract.json"
echo ""

# --- WPF fixture (Windows) ---
echo "-- WPF fixture --"
check_file_exists "wpf/Fixture.csproj" "$FIXTURES/wpf/Fixture.csproj"
check_file_exists "wpf/MainWindow.xaml" "$FIXTURES/wpf/MainWindow.xaml"
check_file_exists "wpf/MainWindow.xaml.cs" "$FIXTURES/wpf/MainWindow.xaml.cs"
check_file_exists "wpf/golden-contract.json" "$FIXTURES/wpf/golden-contract.json"
check_valid_json "wpf/golden-contract.json valid JSON" "$FIXTURES/wpf/golden-contract.json"
check_golden_contract "wpf/golden-contract.json schema" "$FIXTURES/wpf/golden-contract.json"
echo ""

# --- Summary ---
echo "--- Results: $pass passed, $fail failed, $skip skipped ---"

if ((fail > 0)); then
  exit 1
fi
