#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: verify that all computer-use fixture applications have the
# expected source files, that their sources actually build (compiled for the
# AppKit fixture, syntax-checked for the interpreted Electron and GTK
# fixtures), and that every golden contract is well-formed JSON that conforms
# to the golden-contract schema.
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
check_file_exists "appkit/fixture.m" "$FIXTURES/appkit/fixture.m"
check_file_exists "appkit/Info.plist" "$FIXTURES/appkit/Info.plist"
check_file_exists "appkit/golden-contract.json" "$FIXTURES/appkit/golden-contract.json"
check_valid_json "appkit/golden-contract.json valid JSON" "$FIXTURES/appkit/golden-contract.json"
check_golden_contract "appkit/golden-contract.json schema" "$FIXTURES/appkit/golden-contract.json"

# The AppKit fixture's root accessibility node is named by LaunchServices from
# CFBundleName, so Info.plist's CFBundleName must equal the golden contract's
# top-level tree name.  This check is platform-independent (plutil is macOS
# only, so parse the plist with grep/sed rather than a plist tool).
appkit_plist_name="$(tr -d '\n' <"$FIXTURES/appkit/Info.plist" |
  sed -n 's/.*<key>CFBundleName<\/key>[[:space:]]*<string>\([^<]*\)<\/string>.*/\1/p')"
appkit_contract_name="$(jq -r '.tree.name' "$FIXTURES/appkit/golden-contract.json")"
if [[ -n "$appkit_plist_name" && "$appkit_plist_name" == "$appkit_contract_name" ]]; then
  echo "  PASS  appkit/Info.plist CFBundleName matches golden contract tree name"
  pass=$((pass + 1))
else
  echo "  FAIL  appkit/Info.plist CFBundleName matches golden contract tree name"
  echo "    Info.plist CFBundleName: '${appkit_plist_name}'"
  echo "    golden contract .tree.name: '${appkit_contract_name}'"
  fail=$((fail + 1))
fi

# Actually build the AppKit fixture on macOS, exactly the way it is meant to be
# built: as a minimal `.app` bundle.  Two guarantees ride on this.
#
# 1. The fixture is deliberately Objective-C rather than Swift so that it builds
#    with the dev shell's clang against the Nix-pinned macOS SDK, with no Xcode
#    toolchain involved.  A real compile is the only check that keeps that
#    honest.
# 2. The bundle layout is what makes LaunchServices report the application as
#    "Agent Harbor Test Fixture" instead of "fixture"; a bare executable (even
#    one carrying the same plist in a `-sectcreate __TEXT __info_plist`
#    section) does not satisfy the golden contract's root node.  Building the
#    bundle here keeps the tested artifact identical to the working one.
if [[ "$(uname -s)" == "Darwin" ]]; then
  appkit_build_dir="$(mktemp -d)"
  appkit_app="$appkit_build_dir/Fixture.app"
  appkit_build_log="$appkit_build_dir/build.log"
  mkdir -p "$appkit_app/Contents/MacOS"
  cp "$FIXTURES/appkit/Info.plist" "$appkit_app/Contents/Info.plist"
  if clang -Wall -o "$appkit_app/Contents/MacOS/fixture" "$FIXTURES/appkit/fixture.m" \
    -framework Cocoa -fobjc-arc >"$appkit_build_log" 2>&1 &&
    [[ -x "$appkit_app/Contents/MacOS/fixture" ]]; then
    echo "  PASS  appkit fixture builds as Fixture.app"
    pass=$((pass + 1))
  else
    echo "  FAIL  appkit fixture builds as Fixture.app"
    sed 's/^/    /' "$appkit_build_log"
    fail=$((fail + 1))
  fi

  # The built bundle must link only against system frameworks: no Xcode paths
  # and no /nix/store paths may leak into the artifact.
  if [[ -x "$appkit_app/Contents/MacOS/fixture" ]]; then
    appkit_bad_libs="$(otool -L "$appkit_app/Contents/MacOS/fixture" |
      tail -n +2 | awk '{print $1}' | grep -E '^(/nix/store|/Applications/Xcode|.*/Xcode\.app)' || true)"
    if [[ -z "$appkit_bad_libs" ]]; then
      echo "  PASS  appkit fixture links only system libraries"
      pass=$((pass + 1))
    else
      echo "  FAIL  appkit fixture links only system libraries"
      printf '    %s\n' $appkit_bad_libs
      fail=$((fail + 1))
    fi
  fi

  rm -rf "$appkit_build_dir"
else
  echo "  SKIP  appkit fixture builds as Fixture.app  (not macOS)"
  skip=$((skip + 1))
  echo "  SKIP  appkit fixture links only system libraries  (not macOS)"
  skip=$((skip + 1))
fi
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
