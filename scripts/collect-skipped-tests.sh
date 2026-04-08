#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Collect and report tests that were skipped in CI.
#
# This script collects all skipped test records from the .ci-skipped-tests directory,
# combines them, and generates either a markdown report (for PR comments) or a
# simple text summary.
#
# Usage:
#   collect-skipped-tests.sh [--format=FORMAT] [--output=FILE]
#
# Options:
#   --format=FORMAT   Output format: 'markdown' (default), 'text', or 'json'
#   --output=FILE     Write output to FILE instead of stdout
#   --github-output   Write GitHub Actions output variables (has_skipped, skip_count, body)
#
# Exit codes:
#   0 - Success (report generated or no skipped tests)
#   1 - Error processing files

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
SKIPPED_TESTS_DIR="${ROOT_DIR}/.ci-skipped-tests"

FORMAT="markdown"
OUTPUT=""
GITHUB_OUTPUT_MODE=false

# Parse arguments
while [[ $# -gt 0 ]]; do
  case $1 in
  --format=*)
    FORMAT="${1#*=}"
    shift
    ;;
  --output=*)
    OUTPUT="${1#*=}"
    shift
    ;;
  --github-output)
    GITHUB_OUTPUT_MODE=true
    shift
    ;;
  -h | --help)
    echo "Usage: $0 [--format=FORMAT] [--output=FILE] [--github-output]"
    echo ""
    echo "Collect and report tests that were skipped in CI."
    echo ""
    echo "Options:"
    echo "  --format=FORMAT   Output format: 'markdown' (default), 'text', or 'json'"
    echo "  --output=FILE     Write output to FILE instead of stdout"
    echo "  --github-output   Write GitHub Actions output variables"
    exit 0
    ;;
  *)
    echo "Unknown option: $1" >&2
    exit 1
    ;;
  esac
done

# Check if skipped tests directory exists and has files
if [[ ! -d "${SKIPPED_TESTS_DIR}" ]]; then
  if [[ "${GITHUB_OUTPUT_MODE}" == "true" ]] && [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    echo "has_skipped=false" >>"${GITHUB_OUTPUT}"
    echo "skip_count=0" >>"${GITHUB_OUTPUT}"
  fi
  if [[ "${FORMAT}" == "text" ]]; then
    echo "No skipped tests directory found."
  fi
  exit 0
fi

# Find all .txt files in the directory
shopt -s nullglob
TXT_FILES=("${SKIPPED_TESTS_DIR}"/*.txt)
shopt -u nullglob

if [[ ${#TXT_FILES[@]} -eq 0 ]]; then
  if [[ "${GITHUB_OUTPUT_MODE}" == "true" ]] && [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    echo "has_skipped=false" >>"${GITHUB_OUTPUT}"
    echo "skip_count=0" >>"${GITHUB_OUTPUT}"
  fi
  if [[ "${FORMAT}" == "text" ]]; then
    echo "No skipped test records found."
  fi
  exit 0
fi

# Combine all files, sort, and deduplicate
COMBINED=$(cat "${TXT_FILES[@]}" 2>/dev/null | sort -u)

if [[ -z "${COMBINED}" ]]; then
  if [[ "${GITHUB_OUTPUT_MODE}" == "true" ]] && [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    echo "has_skipped=false" >>"${GITHUB_OUTPUT}"
    echo "skip_count=0" >>"${GITHUB_OUTPUT}"
  fi
  if [[ "${FORMAT}" == "text" ]]; then
    echo "No skipped test records found."
  fi
  exit 0
fi

# Count unique skipped tests
SKIP_COUNT=$(echo "${COMBINED}" | wc -l | tr -d ' ')

# Generate output based on format
generate_output() {
  case "${FORMAT}" in
  markdown)
    echo "### Tests Skipped in CI"
    echo ""
    echo "**${SKIP_COUNT} test(s)** were skipped in this CI run."
    echo ""
    echo "<details>"
    echo "<summary>Click to see skipped tests</summary>"
    echo ""
    echo "| Test Name | Reason |"
    echo "|-----------|--------|"
    while IFS='|' read -r test reason; do
      test=$(echo "${test}" | xargs) # trim whitespace
      reason=$(echo "${reason}" | xargs)
      echo "| \`${test}\` | ${reason} |"
    done <<<"${COMBINED}"
    echo ""
    echo "</details>"
    echo ""
    echo "_See [docs/contributors/how-to-skip-tests-in-CI.md](docs/contributors/how-to-skip-tests-in-CI.md) for information about CI-skipped tests._"
    ;;
  text)
    local report_file="${ROOT_DIR}/.ci-skipped-tests/report.txt"
    {
      echo "=== Skipped Tests Report ==="
      echo "Total: ${SKIP_COUNT} test(s) skipped"
      echo ""
      echo "Test Name | Reason"
      echo "----------|-------"
      echo "${COMBINED}"
    } >"${report_file}"
    echo "${SKIP_COUNT} test(s) skipped. Full list: ${report_file}"
    ;;
  json)
    echo "{"
    echo "  \"count\": ${SKIP_COUNT},"
    echo "  \"tests\": ["
    local first=true
    while IFS='|' read -r test reason; do
      test=$(echo "${test}" | xargs | sed 's/"/\\"/g')
      reason=$(echo "${reason}" | xargs | sed 's/"/\\"/g')
      if [[ "${first}" == "true" ]]; then
        first=false
      else
        echo ","
      fi
      printf '    {"name": "%s", "reason": "%s"}' "${test}" "${reason}"
    done <<<"${COMBINED}"
    echo ""
    echo "  ]"
    echo "}"
    ;;
  *)
    echo "Unknown format: ${FORMAT}" >&2
    exit 1
    ;;
  esac
}

# Write output
if [[ -n "${OUTPUT}" ]]; then
  generate_output >"${OUTPUT}"
else
  generate_output
fi

# Write GitHub Actions output if requested
if [[ "${GITHUB_OUTPUT_MODE}" == "true" ]] && [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  echo "has_skipped=true" >>"${GITHUB_OUTPUT}"
  echo "skip_count=${SKIP_COUNT}" >>"${GITHUB_OUTPUT}"

  # Write the markdown body using heredoc delimiter
  {
    echo 'body<<SKIPPED_TESTS_EOF'
    FORMAT="markdown" generate_output
    echo 'SKIPPED_TESTS_EOF'
  } >>"${GITHUB_OUTPUT}"
fi

echo "Found ${SKIP_COUNT} skipped test(s)" >&2
