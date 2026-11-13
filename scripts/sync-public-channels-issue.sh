#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Keep ONE GitHub issue in step with the public release channels: open it
# while a channel is not current, update it when what lags changes, leave it
# alone when nothing changed, and close it when every channel is current
# (PKG-AREQ3 in specs/Packaging.md, "Release gate and daily check"). The daily
# workflow .github/workflows/public-channels-daily.yml runs this after the
# probe.
#
# Usage:
#   scripts/sync-public-channels-issue.sh --repo <owner/name> --tag <vX.Y.Z> \
#     --report <file> [--probe-exit <n>]
#
#   --repo        the repository that holds the issue
#   --tag         the release the probe was asked about (named in the issue)
#   --report      the probe's stdout (scripts/check-public-channels.sh, or the
#                 report file of scripts/wait-for-public-channels.sh)
#   --probe-exit  the probe's exit status. A status other than 0 or 1 means
#                 the probe did not run (no report to trust): the issue is
#                 left as it is and the script fails.
#
# Environment:
#   GH  the GitHub CLI to use (default `gh`; authenticated through GH_TOKEN,
#       which needs `issues: write`). Tests substitute a recording fake.
#   GITHUB_SERVER_URL, GITHUB_REPOSITORY, GITHUB_RUN_ID: when set, the issue
#       text links the run that observed the state.
#
# How the issue is found: the open issue carrying the label
# `public-channels-lag`. Its body ends with a marker comment holding a digest
# of what lags (the tag and the failing rows); an identical digest means there
# is nothing new to say, so the script does nothing and the daily run adds no
# noise. If several open issues carry the label (someone opened one by hand),
# the lowest number is the one maintained and the others are left alone.
#
# Statuses that fail are decided by scripts/lib/public-channels-report.sh, the
# same code the release gate uses, so the two agree (INFO never fails).
#
# Exit status: 0 done (including "nothing to do"); 1 a `gh` call failed;
# 2 usage error or the probe did not run.

set -uo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=lib/public-channels-report.sh
source "${here}/lib/public-channels-report.sh"

readonly LABEL="public-channels-lag"
readonly TITLE="Public release channels are not on the latest release"
readonly MARKER_PREFIX="public-channels-digest:"
# jq program that turns `gh issue list --json number,body` into
# "<number><TAB><digest or empty>" lines, lowest number first. Exposed as a
# variable so the test can run it with the real jq on a real JSON sample.
readonly LIST_JQ='sort_by(.number) | .[] | "\(.number)\t\((.body // "") | capture("<!-- public-channels-digest: (?<d>[0-9a-f]+) -->").d // "")"'

usage() {
  sed -n '/^# Usage:/,/^# Environment:/p' "${BASH_SOURCE[0]}" | sed -e '$d' -e 's/^# \{0,1\}//'
}

die() {
  echo "sync-public-channels-issue: $*" >&2
}

# digest_of TAG ROWS: sha256 of the tag and the failing rows, as hex.
digest_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    printf '%s\n%s\n' "$1" "$2" | sha256sum | cut -d' ' -f1
  else
    printf '%s\n%s\n' "$1" "$2" | shasum -a 256 | cut -d' ' -f1
  fi
}

# render_body TAG ROWS DIGEST: the issue body, on stdout. The backticks in the
# format strings are literal Markdown, not command substitution.
# shellcheck disable=SC2016
render_body() {
  local tag="$1" rows="$2" digest="$3" line
  printf 'The public release channels do not all serve **%s**, the latest release. ' "$tag"
  printf 'Requirement PKG-AREQ3 in `specs/Packaging.md` says every channel is kept in sync with the latest release.\n\n'
  printf 'Channels not current:\n\n'
  while IFS= read -r line; do
    printf -- '- `%s`: %s. Source: %s\n  `%s`\n' \
      "$(pcr_channel "$line")" "$(pcr_status "$line")" "$(pcr_url "$line")" "$line"
  done <<<"$rows"
  printf '\nReproduce with `scripts/check-public-channels.sh %s`.' "$tag"
  if [ -n "${GITHUB_SERVER_URL:-}" ] && [ -n "${GITHUB_REPOSITORY:-}" ] && [ -n "${GITHUB_RUN_ID:-}" ]; then
    printf ' Observed by %s/%s/actions/runs/%s.' "$GITHUB_SERVER_URL" "$GITHUB_REPOSITORY" "$GITHUB_RUN_ID"
  fi
  printf '\n\nA channel can stay listed for a known reason that is recorded in `specs/Packaging.md` (section "Release gate and daily check"), for example the install script until the first release that carries the Apple Silicon fix, or the nixpkgs package until its release job exists; the issue then stays open, correctly, until that reason is gone.'
  printf '\n\nThis issue is maintained by the daily public-channels check and closes by itself when every channel is current.\n\n'
  printf '<!-- %s %s -->\n' "$MARKER_PREFIX" "$digest"
}

main() {
  local repo="" tag="" report="" probe_exit="" gh_cmd rows digest listing number old_digest body_file rc

  while [ "$#" -gt 0 ]; do
    case "$1" in
    -h | --help)
      usage
      return 0
      ;;
    --repo | --tag | --report | --probe-exit)
      if [ "$#" -lt 2 ]; then
        die "$1 needs a value"
        return 2
      fi
      case "$1" in
      --repo) repo="$2" ;;
      --tag) tag="$2" ;;
      --report) report="$2" ;;
      --probe-exit) probe_exit="$2" ;;
      esac
      shift 2
      ;;
    *)
      usage >&2
      return 2
      ;;
    esac
  done
  if [ -z "$repo" ] || [ -z "$tag" ] || [ -z "$report" ]; then
    usage >&2
    return 2
  fi
  if [ ! -r "$report" ]; then
    die "cannot read the report: $report"
    return 2
  fi
  case "$probe_exit" in
  '' | 0 | 1) ;;
  *)
    die "the probe did not run (exit ${probe_exit}); leaving the issue as it is"
    return 2
    ;;
  esac
  gh_cmd="${GH:-gh}"

  rows="$(pcr_failing_rows <"$report")"
  if [ -z "$rows" ] && [ "$probe_exit" = 1 ]; then
    die "the probe exited 1 but its report names no failing channel; not touching the issue"
    return 2
  fi
  if [ -z "$rows" ] && [ -z "$(pcr_rows <"$report")" ]; then
    die "the report holds no channel rows; not touching the issue"
    return 2
  fi

  if ! listing="$("$gh_cmd" issue list -R "$repo" --label "$LABEL" --state open --limit 100 \
    --json number,body --jq "$LIST_JQ" 2>&1)"; then
    die "gh issue list failed: ${listing}"
    return 1
  fi
  number="$(printf '%s\n' "$listing" | head -n 1 | cut -f1)"
  old_digest="$(printf '%s\n' "$listing" | head -n 1 | cut -f2)"
  if [ "$(printf '%s\n' "$listing" | grep -c .)" -gt 1 ]; then
    die "several open issues carry the label ${LABEL}; maintaining #${number} only"
  fi

  if [ -z "$rows" ]; then
    if [ -z "$number" ]; then
      echo "all public channels are current and no issue is open: nothing to do"
      return 0
    fi
    "$gh_cmd" issue close "$number" -R "$repo" --comment \
      "Every public channel serves ${tag} again; closing." >/dev/null || {
      die "gh issue close #${number} failed"
      return 1
    }
    echo "closed issue #${number}: all public channels are current"
    return 0
  fi

  digest="$(digest_of "$tag" "$rows")"
  if [ -n "$number" ] && [ "$old_digest" = "$digest" ]; then
    echo "issue #${number} already describes this state: nothing to do"
    return 0
  fi

  body_file="$(mktemp)" || {
    die "cannot create a temporary file"
    return 1
  }
  render_body "$tag" "$rows" "$digest" >"$body_file"
  rc=0
  if [ -z "$number" ]; then
    # `--force` makes label creation idempotent: it updates an existing label.
    "$gh_cmd" label create "$LABEL" -R "$repo" --force \
      --description "A public release channel is not on the latest release" --color B60205 >/dev/null || rc=1
    if [ "$rc" -eq 0 ]; then
      "$gh_cmd" issue create -R "$repo" --title "$TITLE" --label "$LABEL" --body-file "$body_file" >/dev/null || rc=1
    fi
    [ "$rc" -eq 0 ] && echo "opened an issue: $(pcr_channel_list <"$report")"
  else
    "$gh_cmd" issue edit "$number" -R "$repo" --body-file "$body_file" >/dev/null || rc=1
    if [ "$rc" -eq 0 ]; then
      "$gh_cmd" issue comment "$number" -R "$repo" \
        --body "What lags for ${tag} changed: $(pcr_channel_list <"$report")" >/dev/null || rc=1
    fi
    [ "$rc" -eq 0 ] && echo "updated issue #${number}: $(pcr_channel_list <"$report")"
  fi
  rm -f -- "$body_file"
  if [ "$rc" -ne 0 ]; then
    die "a gh call failed while writing the issue"
    return 1
  fi
  return 0
}

main "$@"
