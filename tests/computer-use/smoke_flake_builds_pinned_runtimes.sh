#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: verify that the Nix flake provides all pinned computer-use
# runtimes with the expected version strings.
#
# Run inside the Nix dev shell (just computer-use-smoke).

set -euo pipefail

pass=0
fail=0
skip=0

check_output() {
  local label="$1"
  local pattern="$2"
  shift 2
  local out
  if out=$("$@" 2>&1) && echo "$out" | grep -qE "$pattern"; then
    echo "  PASS  $label  ($out)"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label  (got: ${out:-<empty>})"
    fail=$((fail + 1))
  fi
}

echo "=== Computer-Use Pinned Runtimes Smoke Test ==="
echo ""

# Node.js
check_output "node --version" "^v[0-9]+" node --version

# Appium (npx-based wrapper — first run may download; allow extra time)
check_output "appium --version" "^[0-9]+\." appium --version

# FFmpeg
check_output "ffmpeg -version" "ffmpeg version" ffmpeg -version

# Electron (just check the binary exists and prints a version)
check_output "electron --version" "^v[0-9]+" electron --version

# RustDesk (GUI app — no --version flag in headless mode; verify via Nix store path)
rustdesk_bin="$(command -v rustdesk || true)"
if [[ -n "$rustdesk_bin" ]]; then
  check_output "rustdesk version (store path)" "rustdesk-[0-9]" readlink -f "$rustdesk_bin"
else
  echo "  FAIL  rustdesk version (store path)  (binary not found)"
  fail=$((fail + 1))
fi

# --- Linux-only checks ---

if [[ "$(uname -s)" == "Linux" ]]; then
  # Tesseract OCR
  check_output "tesseract --version" "^tesseract [0-9]" tesseract --version

  # AT-SPI2 via pkg-config
  check_output "pkg-config atspi-2" "^[0-9]" pkg-config --modversion atspi-2

  webdriver_bin="$(command -v selenium-webdriver-at-spi-run || true)"
  if [[ -n "$webdriver_bin" ]]; then
    webdriver_root="$(dirname "$(dirname "$(readlink -f "$webdriver_bin")")")"
    webdriver_py="$webdriver_root/share/selenium-webdriver-at-spi/selenium-webdriver-at-spi.py"
    check_output \
      "selenium-webdriver-at-spi nullable names patch" \
      'accessible\.name or ""' \
      grep -E 'accessible\.name or ""' "$webdriver_py"
    check_output \
      "selenium-webdriver-at-spi nullable descriptions patch" \
      'accessible\.description or ""' \
      grep -E 'accessible\.description or ""' "$webdriver_py"
  else
    echo "  FAIL  selenium-webdriver-at-spi patches  (binary not found)"
    fail=$((fail + 1))
  fi
else
  echo "  SKIP  tesseract --version  (not Linux)"
  echo "  SKIP  pkg-config atspi-2   (not Linux)"
  echo "  SKIP  selenium-webdriver-at-spi patches  (not Linux)"
  skip=$((skip + 4))
fi

echo ""
echo "--- Results: $pass passed, $fail failed, $skip skipped ---"

if ((fail > 0)); then
  exit 1
fi
