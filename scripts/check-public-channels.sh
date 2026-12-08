#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Report the version every public Agent Harbor release channel serves, and fail
# when one lags or cannot be read (PKG-AREQ1 to PKG-AREQ4 in
# specs/Packaging.md, "Public Release Channels").
#
# Usage:
#   scripts/check-public-channels.sh [<version>]
#   scripts/check-public-channels.sh --prefix _staging/<run id> <version>
#
# --prefix   run only the channel 3 Windows checks (windows/latest/SHA256SUMS
#            and the files it names), against <prefix>/windows/ instead of
#            windows/: what a release dry run uploads with
#            scripts/upload-windows-cloudflare.sh --staging-run-id <run id>.
#            The version is required.
# <version>  the release to expect, with or without a leading "v" (0.6.17,
#            v0.6.17). Default: the highest vX.Y.Z tag of the product
#            repository, read with `git ls-remote` using YOUR git credentials
#            (the repository is internal and its tag list is not anonymous),
#            from AH_RELEASE_REPO_URL (default
#            https://github.com/agent-harbor/agent-harbor.git). The channels
#            themselves are probed WITHOUT credentials, as a user would see
#            them; the default is deliberately not read from a channel, so a
#            lagging channel cannot redefine "latest". In CI pass the tag.
#
# Output, one line per channel in the order of the spec's table (website first):
#
#   <channel> | <version found> | <source URL> | <STATUS>[: <detail>]
#
# STATUS is OK, LAGS (another version, or the expected one is missing),
# UNREADABLE (not readable anonymously), RETIRED (the channel still serves the
# CLI-only agent-harbor-cli or Homebrew formula, which PKG-AREQ10 retired; the
# tap's formula line appears only while the formula exists), MACOS (version right, but the
# macOS entry names Intel or the website does not say Apple Silicon) or INFO
# (informational: the GitHub release repository, which is not a public channel
# while it is internal; INFO never affects the exit status).
#
# Exit status:
#   0  every channel is OK (INFO rows are ignored)
#   1  a channel lags, cannot be read or violates PKG-AREQ4
#   2  usage error, or the expected version cannot be determined
#
# Environment: CHANNEL_FIXTURES_DIR, CHANNEL_RECORD_DIR, CHANNEL_MAX_TIME and
# CHANNEL_CONNECT_TIME (see scripts/lib/public-channels.sh); AH_RELEASE_REPO_URL.
# Retries are the caller's business (the release gate retries; this is one shot).
#
# The work is done by scripts/lib/public-channels.sh, which other tools can
# source; this file only resolves the version, runs the probes and sets the
# exit status.

set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/public-channels.sh
source "${here}/lib/public-channels.sh"

usage() {
  sed -n '/^# Usage:/,/^# Output/p' "${BASH_SOURCE[0]}" | sed -e '$d' -e 's/^# \{0,1\}//'
}

# format_record: turn TAB-separated result records on stdin into report lines.
format_record() {
  local channel ver url status detail
  while IFS=$'\t' read -r channel ver url status detail; do
    [ "$ver" = "-" ] && ver="not found"
    if [ "$detail" = "-" ] || [ -z "$detail" ]; then
      printf '%s | %s | %s | %s\n' "$channel" "$ver" "$url" "$status"
    else
      printf '%s | %s | %s | %s: %s\n' "$channel" "$ver" "$url" "$status" "$detail"
    fi
  done
}

main() {
  local expected="" scratch records count info not_ok reason prefix=""

  case "${1:-}" in
  -h | --help)
    usage
    return 0
    ;;
  --prefix)
    prefix="${2:-}"
    # A dry run's staging prefix only: never the published windows/ tree, and
    # nothing that could name another directory.
    if ! [[ "$prefix" =~ ^_staging/[A-Za-z0-9_-]+$ ]]; then
      echo "check-public-channels: --prefix must be _staging/<run id> (got '${prefix}')" >&2
      return 2
    fi
    if [ "$#" -ne 3 ]; then
      usage >&2
      return 2
    fi
    shift 2
    ;;
  esac
  if [ "$#" -gt 1 ]; then
    usage >&2
    return 2
  fi
  if ! command -v curl >/dev/null 2>&1; then
    echo "check-public-channels: curl is required" >&2
    return 2
  fi

  if [ "$#" -eq 1 ]; then
    expected="${1#v}"
    if ! pc_valid_version "$expected"; then
      echo "check-public-channels: '$1' is not a release version like 0.6.17" >&2
      return 2
    fi
  elif ! expected="$(latest_release_tag "${AH_RELEASE_REPO_URL:-}")"; then
    echo "check-public-channels: cannot determine the latest tag: ${expected}. Pass the version." >&2
    return 2
  fi

  scratch="$(mktemp -d)" || {
    echo "check-public-channels: cannot create a scratch directory" >&2
    return 2
  }
  if [ -n "$prefix" ]; then
    echo "# probing the Windows feed under ${PC_DOWNLOADS_URL}/${prefix}/windows for v${expected}" >&2
    records="$(probe_downloads_windows "$scratch" "$expected" "${PC_DOWNLOADS_URL}/${prefix}/windows")"
  else
    echo "# probing public channels for v${expected}" >&2
    records="$(run_all_probes "$scratch" "$expected")"
  fi
  rm -rf -- "${scratch:?}"

  printf '%s\n' "$records" | format_record

  # INFO rows are reported but are not public channels: they are neither
  # counted nor able to fail the run.
  info="$(printf '%s\n' "$records" | awk -F'\t' '$4 == "INFO"' | wc -l | tr -d ' ')"
  count="$(printf '%s\n' "$records" | awk -F'\t' '$4 != "INFO"' | grep -c .)"
  not_ok="$(printf '%s\n' "$records" | awk -F'\t' '$4 != "OK" && $4 != "INFO"' | wc -l | tr -d ' ')"
  if [ "$not_ok" -ne 0 ]; then
    reason="$(printf '%s\n' "$records" | awk -F'\t' '$4 != "OK" && $4 != "INFO" { printf "%s%s(%s)", sep, $1, $4; sep = " " }')"
    echo "# ${not_ok} of ${count} channels not current: ${reason}" >&2
    return 1
  fi
  echo "# all ${count} channels serve v${expected} (${info} informational row(s) not counted)" >&2
  return 0
}

main "$@"
