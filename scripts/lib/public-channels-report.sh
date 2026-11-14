# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# shellcheck shell=bash
#
# Reading the report of scripts/check-public-channels.sh. The release gate
# (scripts/wait-for-public-channels.sh) and the daily issue handler
# (scripts/sync-public-channels-issue.sh) both decide "which channels are not
# current" through these functions, so the two can never disagree about which
# statuses fail (specs/Packaging.md, "Release gate and daily check").
#
# A report line is `<channel> | <version> | <url> | <STATUS>[: <detail>]`;
# lines starting with `#` are the probe's own commentary and are ignored.
# Defines functions only; sets no shell options and never calls `exit`.

# pcr_rows: report rows on stdin, one per line, comments and blanks dropped.
pcr_rows() {
  grep -E '^[a-z0-9][a-z0-9-]* \| ' || true
}

# pcr_status LINE: the STATUS word of a row (OK, LAGS, UNREADABLE, MACOS, INFO).
pcr_status() {
  local rest="${1#*|}"
  rest="${rest#*|}"
  rest="${rest#*|}"
  rest="${rest# }"
  printf '%s' "${rest%%:*}" | tr -d ' '
}

# pcr_failing_rows: the rows on stdin that fail the run. Everything except OK
# and INFO fails; an unknown status fails too, so a status added to the probe
# later is never silently ignored. INFO rows (not a public channel) never fail.
pcr_failing_rows() {
  local line status
  while IFS= read -r line; do
    status="$(pcr_status "$line")"
    case "$status" in
    OK | INFO) ;;
    *) printf '%s\n' "$line" ;;
    esac
  done < <(pcr_rows)
}

# pcr_channel LINE: the channel name of a row.
pcr_channel() {
  printf '%s' "${1%% |*}"
}

# pcr_url LINE: the source URL of a row.
pcr_url() {
  local rest="${1#*|}"
  rest="${rest#*|}"
  rest="${rest# }"
  printf '%s' "${rest%% |*}"
}

# pcr_channel_list: "name(STATUS) name(STATUS)" for the failing rows on stdin.
pcr_channel_list() {
  local line sep=""
  while IFS= read -r line; do
    printf '%s%s(%s)' "$sep" "$(pcr_channel "$line")" "$(pcr_status "$line")"
    sep=" "
  done < <(pcr_failing_rows)
}
