#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Helpers for classifying files bundled into macOS release artifacts.
#
# References:
#   - Mach-O File Format
#     https://developer.apple.com/documentation/kernel/mach-o

is_macho_file() {
  local candidate="$1"

  [[ -f "$candidate" ]] || return 1

  local file_type
  file_type=$(file -b "$candidate" 2>/dev/null || true)

  [[ "$file_type" == *"Mach-O"* ]]
}

should_verify_cli_code_object() {
  local candidate="$1"

  [[ -f "$candidate" && -x "$candidate" ]] || return 1
  is_macho_file "$candidate"
}
