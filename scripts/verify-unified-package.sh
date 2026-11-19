#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# M2 Verification: Verify the unified agent-harbor package structure.
#
# This script checks that the package consolidation (M2) is correctly
# configured by examining the packaging files for consistency.
#
# Usage:
#   scripts/verify-unified-package.sh

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

errors=0
warnings=0

pass() { echo "  PASS: $1"; }
fail() {
  echo "  FAIL: $1"
  errors=$((errors + 1))
}
warn() {
  echo "  WARN: $1"
  warnings=$((warnings + 1))
}

echo "=== M2 Unified Package Verification ==="
echo ""

# 1. Check nfpm agent-harbor.yaml includes Electron and ah-lib references
echo "--- nfpm agent-harbor.yaml ---"
nfpm_file="$REPO_ROOT/packaging/nfpm/agent-harbor.yaml"
if [ -f "$nfpm_file" ]; then
  if grep -q 'ELECTRON_DIR' "$nfpm_file"; then
    pass "nfpm config references Electron app assets (ELECTRON_DIR)"
  else
    fail "nfpm config missing Electron app assets reference"
  fi
  if grep -q 'AHLIB_DIR' "$nfpm_file"; then
    pass "nfpm config references ah-lib (AHLIB_DIR)"
  else
    fail "nfpm config missing ah-lib reference"
  fi
  if grep -q 'nodejs' "$nfpm_file"; then
    pass "nfpm config declares nodejs dependency"
  else
    fail "nfpm config missing nodejs dependency"
  fi
  if grep -q 'grim' "$nfpm_file"; then
    pass "nfpm config declares grim dependency"
  else
    fail "nfpm config missing grim dependency"
  fi
  if grep -q 'LIBDIR}/appium' "$nfpm_file"; then
    pass "nfpm config bundles Appium package data"
  else
    fail "nfpm config missing Appium package data"
  fi
else
  fail "nfpm config not found: $nfpm_file"
fi

echo ""

# 2. Check electron-builder.yml uses agent-harbor (not agent-harbor-gui)
echo "--- electron-builder.yml ---"
eb_file="$REPO_ROOT/electron-app/electron-builder.yml"
if [ -f "$eb_file" ]; then
  if grep -q 'packageName: agent-harbor-gui' "$eb_file"; then
    fail "electron-builder still uses agent-harbor-gui package name"
  else
    pass "electron-builder no longer uses agent-harbor-gui package name"
  fi
  if grep -q 'packageName: agent-harbor' "$eb_file"; then
    pass "electron-builder uses agent-harbor package name"
  else
    fail "electron-builder missing agent-harbor package name"
  fi
else
  fail "electron-builder config not found: $eb_file"
fi

echo ""

# 3. Check nix/packages.nix no longer exposes agent-harbor-cli as a public package
echo "--- nix/packages.nix ---"
nix_file="$REPO_ROOT/nix/packages.nix"
if [ -f "$nix_file" ]; then
  # agent-harbor-cli should not appear in the packages output section
  if grep -q 'agent-harbor-cli = agent-harbor-cli;' "$nix_file"; then
    fail "nix packages.nix still exposes agent-harbor-cli as a public package"
  else
    pass "nix packages.nix does not expose agent-harbor-cli as a public package"
  fi
  if grep -q 'ah-lib' "$nix_file"; then
    pass "nix packages.nix references ah-lib"
  else
    fail "nix packages.nix missing ah-lib reference"
  fi
  if grep -q 'config.legacyPackages.appium' "$nix_file"; then
    pass "nix packages.nix includes Appium in full package runtime dependencies"
  else
    fail "nix packages.nix missing Appium runtime dependency"
  fi
  if grep -q 'config.legacyPackages.seleniumWebdriverAtSpi' "$nix_file"; then
    pass "nix packages.nix includes selenium-webdriver-at-spi in full package runtime dependencies"
  else
    fail "nix packages.nix missing selenium-webdriver-at-spi runtime dependency"
  fi
  if grep -q 'pkgs.grim' "$nix_file"; then
    pass "nix packages.nix includes grim in full package runtime dependencies"
  else
    fail "nix packages.nix missing grim runtime dependency"
  fi
else
  fail "nix packages.nix not found: $nix_file"
fi

echo ""

# 4. Check Homebrew formula includes Electron/ah-lib
echo "--- Homebrew formula ---"
brew_file="$REPO_ROOT/packaging/homebrew/agent-harbor.rb"
if [ -f "$brew_file" ]; then
  if grep -q 'ah-lib' "$brew_file"; then
    pass "Homebrew formula references ah-lib"
  else
    fail "Homebrew formula missing ah-lib reference"
  fi
  if grep -q 'node' "$brew_file"; then
    pass "Homebrew formula depends on node"
  else
    warn "Homebrew formula missing node dependency"
  fi
else
  fail "Homebrew formula not found: $brew_file"
fi

echo ""

# 5. Check the install script offers exactly the published nfpm variants.
# (This check used to assert that install.sh never names agent-harbor-cli.
# agent-harbor-cli is still published, from packaging/nfpm/agent-harbor-cli.yaml,
# and the one installer offers it as --variant agent-harbor-cli / --cli-only,
# so the check now asserts the installer and the nfpm configs agree instead.)
echo "--- install script variants ---"
common_file="$REPO_ROOT/install/lib/common.sh"
variants_line="$(grep -m1 '^PACKAGE_VARIANTS=' "$common_file" 2>/dev/null || true)"
if [ -z "$variants_line" ]; then
  fail "install/lib/common.sh defines no PACKAGE_VARIANTS"
else
  variants_line="${variants_line#PACKAGE_VARIANTS=}"
  variants_line="${variants_line//\"/}"
  for variant in $variants_line; do
    nfpm_variant="$REPO_ROOT/packaging/nfpm/${variant}.yaml"
    if [ -f "$nfpm_variant" ] && grep -qx "name: ${variant}" "$nfpm_variant"; then
      pass "install script variant ${variant} is published (packaging/nfpm/${variant}.yaml)"
    else
      fail "install script variant ${variant} has no packaging/nfpm/${variant}.yaml"
    fi
  done
fi

echo ""

# 6. Check ah-lib directory exists
echo "--- ah-lib ---"
if [ -d "$REPO_ROOT/ah-lib" ]; then
  pass "ah-lib directory exists"
  for subdir in review-agents skills agents; do
    if [ -d "$REPO_ROOT/ah-lib/$subdir" ]; then
      pass "ah-lib/$subdir/ directory exists"
    else
      fail "ah-lib/$subdir/ directory missing"
    fi
  done
else
  fail "ah-lib directory not found"
fi

echo ""

# 7. Check milestones file marks M2 as completed
echo "--- milestones ---"
milestones_file="$REPO_ROOT/milestones/AH-Lib-and-Packaging.milestones.org"
if [ -f "$milestones_file" ]; then
  if grep -A2 'M2: Package consolidation' "$milestones_file" | grep -q 'status: completed'; then
    pass "M2 milestone marked as completed"
  else
    fail "M2 milestone not marked as completed"
  fi
else
  fail "milestones file not found"
fi

echo ""
echo "=== Summary ==="
echo "Errors: $errors"
echo "Warnings: $warnings"

if [ $errors -gt 0 ]; then
  echo "FAILED: $errors error(s) found"
  exit 1
else
  echo "PASSED: All checks passed"
  exit 0
fi
