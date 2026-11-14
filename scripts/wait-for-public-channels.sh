#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Run the public-channel probe until every channel serves the release, or give
# up and fail naming the channels that do not (PKG-AREQ3 in specs/Packaging.md,
# "Release gate and daily check"). This is the release gate's engine: the
# release workflow cannot finish green while a public channel lags.
#
# Why retry: a CDN, an R2 index or a package-index cache can take minutes to
# serve what was just published, so one failed look is not proof of a lagging
# channel. Why bounded: a channel that never converges (a failed publish job)
# must fail the run in a known time, not hang the release.
#
# Usage:
#   scripts/wait-for-public-channels.sh <version>
#
# <version>  the release to expect (0.6.17 or v0.6.17); required, because the
#            gate must not read "latest" from the channels it is checking.
#
# Environment:
#   GATE_ATTEMPTS     probe runs before giving up (default 25)
#   GATE_INTERVAL     seconds between runs (default 60). The defaults wait at
#                     most 24 minutes between runs, so the gate gives up about
#                     25 to 30 minutes after it starts, plus the probe's own
#                     time (each request is bounded by CHANNEL_MAX_TIME).
#   GATE_MAX_SECONDS  wall-clock budget (default 2400, 40 minutes): when the
#                     next wait would end beyond it, the gate stops retrying
#                     and fails naming the channels, so a slow network cannot
#                     run into the job's timeout-minutes (45) and cancel the
#                     gate before it can say which channel lags
#   GATE_SLEEP        the command used to wait, run as `$GATE_SLEEP <seconds>`
#                     (default `sleep`; tests inject a command that is quick
#                     and may change the fixtures between attempts)
#   GATE_REPORT_FILE  when set, the last probe report is written there (the
#                     daily issue handler reads it)
#   GITHUB_STEP_SUMMARY  when set (GitHub Actions), a summary is appended
#   CHANNEL_FIXTURES_DIR and the other probe variables pass through to
#                     scripts/check-public-channels.sh
#
# Exit status:
#   0  every channel is current (INFO rows are ignored)
#   1  after the last attempt, a channel is lagging, unreadable or violates
#      PKG-AREQ4; the failing channels are named in the final line and in
#      `::error::` annotations
#   2  usage error, or the probe could not run (it exits 2): not retried

set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/public-channels-report.sh
source "${here}/lib/public-channels-report.sh"

probe="${here}/check-public-channels.sh"

usage() {
  sed -n '/^# Usage:/,/^# Environment:/p' "${BASH_SOURCE[0]}" | sed -e '$d' -e 's/^# \{0,1\}//'
}

# positive_int NAME VALUE: fail with a message unless VALUE is an integer >= 1.
positive_int() {
  case "$2" in
  '' | *[!0-9]* | 0)
    echo "wait-for-public-channels: $1 must be a positive integer, got '$2'" >&2
    return 1
    ;;
  esac
}

main() {
  local version attempts interval sleeper report attempt rc failing list max_seconds started

  case "${1:-}" in
  -h | --help)
    usage
    return 0
    ;;
  esac
  if [ "$#" -ne 1 ]; then
    usage >&2
    return 2
  fi
  version="${1#v}"
  attempts="${GATE_ATTEMPTS:-25}"
  interval="${GATE_INTERVAL:-60}"
  sleeper="${GATE_SLEEP:-sleep}"
  positive_int GATE_ATTEMPTS "$attempts" || return 2
  positive_int GATE_INTERVAL "$interval" || return 2
  max_seconds="${GATE_MAX_SECONDS:-2400}"
  positive_int GATE_MAX_SECONDS "$max_seconds" || return 2
  started=$SECONDS

  attempt=1
  while :; do
    echo "# gate attempt ${attempt} of ${attempts}: probing public channels for v${version}" >&2
    report="$("$probe" "v${version}")"
    rc=$?
    printf '%s\n' "$report"
    if [ -n "${GATE_REPORT_FILE:-}" ]; then
      printf '%s\n' "$report" >"$GATE_REPORT_FILE"
    fi
    case "$rc" in
    0)
      echo "gate: every public channel serves v${version} (attempt ${attempt} of ${attempts})"
      summary "All public channels serve v${version} (attempt ${attempt} of ${attempts})."
      return 0
      ;;
    1) ;;
    *)
      echo "gate: the probe could not run (exit ${rc}); not retrying" >&2
      return 2
      ;;
    esac
    failing="$(printf '%s\n' "$report" | pcr_failing_rows)"
    if [ -z "$failing" ]; then
      # The probe failed but names no channel: do not pass, and do not
      # pretend to know what lags.
      failing="(the probe exited 1 without naming a channel)"
    fi
    list="$(printf '%s\n' "$report" | pcr_channel_list)"
    if [ "$attempt" -ge "$attempts" ]; then
      break
    fi
    if [ $((SECONDS - started + interval)) -gt "$max_seconds" ]; then
      echo "# gate: the ${max_seconds}s budget is spent after attempt ${attempt}; not waiting again" >&2
      attempts=$attempt
      break
    fi
    echo "# gate: not current yet: ${list:-unknown}; waiting ${interval}s" >&2
    "$sleeper" "$interval"
    attempt=$((attempt + 1))
  done

  echo "gate: FAILED after ${attempts} attempt(s): channels not current for v${version}: ${list:-unknown}" >&2
  while IFS= read -r line; do
    # GitHub annotation, one per channel, so the run page names each one.
    printf '::error title=Public channel not current::v%s: %s\n' "$version" "$line"
  done <<<"$failing"
  summary "Public channels NOT current for v${version} after ${attempts} attempt(s): ${list:-unknown}"
  return 1
}

# summary TEXT: append TEXT to the GitHub step summary when there is one.
summary() {
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '%s\n' "$1" >>"$GITHUB_STEP_SUMMARY" || true
  fi
}

main "$@"
